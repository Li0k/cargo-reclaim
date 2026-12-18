mod activity;
mod report;
mod revalidate;

pub use report::{ApplyEntryResult, ApplyEntryStatus, ApplyReport, ApplyTotals};

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::path_safety::ProtectedPaths;
use crate::persistence::{
    PersistedPlan, PersistedPlanEntry, PlanPersistenceResult, ensure_plan_usable,
};

use self::activity::ApplyActivity;
use self::revalidate::delete_revalidated_entry;

pub fn validate_persisted_plan_for_apply(
    document: &PersistedPlan,
    now: SystemTime,
) -> PlanPersistenceResult<ApplyReport> {
    ensure_plan_usable(document, now)?;
    Ok(ApplyReport::new(
        document.id.clone(),
        collect_revalidated_entries(document, now),
    ))
}

pub fn execute_persisted_plan_apply(
    document: &PersistedPlan,
    now: SystemTime,
) -> PlanPersistenceResult<ApplyReport> {
    execute_immediate_plan_apply(document, now, false)
}

/// Only an in-memory request may bypass activity protection. Saved plans do not
/// carry this authorization, and all file snapshot checks still apply.
pub(crate) fn execute_immediate_plan_apply(
    document: &PersistedPlan,
    now: SystemTime,
    interrupt_active_build: bool,
) -> PlanPersistenceResult<ApplyReport> {
    ensure_plan_usable(document, now)?;
    Ok(ApplyReport::executed(
        document.id.clone(),
        collect_deleted_entries(document, now, interrupt_active_build),
    ))
}

fn collect_revalidated_entries(document: &PersistedPlan, now: SystemTime) -> Vec<ApplyEntryResult> {
    let mut activity = ApplyActivity::new(document, now);
    let protected = protected_paths(document);
    document
        .body
        .plan
        .entries
        .iter()
        .map(|entry| {
            protected_entry(entry, &protected).unwrap_or_else(|| activity.revalidate(entry))
        })
        .collect()
}

fn collect_deleted_entries(
    document: &PersistedPlan,
    now: SystemTime,
    interrupt_active_build: bool,
) -> Vec<ApplyEntryResult> {
    let mut activity = (!interrupt_active_build).then(|| ApplyActivity::new(document, now));
    let protected = protected_paths(document);
    document
        .body
        .plan
        .entries
        .iter()
        .map(|entry| {
            protected_entry(entry, &protected).unwrap_or_else(|| match &mut activity {
                Some(activity) => activity.revalidate(entry),
                None => revalidate::revalidate_entry(entry),
            })
        })
        .map(delete_revalidated_entry)
        .collect()
}

// Older saved plans may describe a path under two different target
// contexts, even with different actions. Block both sides before the first
// mutation. Sorting by path components keeps each subtree contiguous.
fn conflicting_paths(entries: &[PersistedPlanEntry]) -> Result<HashSet<PathBuf>, String> {
    let mut conflicts = HashSet::new();
    if !entries.iter().any(|e| e.action == "delete") {
        return Ok(conflicts);
    }
    let mut paths = Vec::with_capacity(entries.len());
    for entry in entries {
        let original = Path::new(&entry.snapshot.path);
        let key = if original.is_relative() {
            Cow::Owned(
                std::path::absolute(original)
                    .map_err(|e| format!("cannot resolve planned path: {e}"))?,
            )
        } else {
            Cow::Borrowed(original)
        };
        paths.push((key, original));
    }
    paths.sort_unstable();
    let mut root: Option<(&Path, &Path)> = None;
    for (key, original) in &paths {
        if let Some((ancestor, parent)) = root
            && key.starts_with(ancestor)
        {
            conflicts.insert(parent.to_owned());
            conflicts.insert(original.to_path_buf());
        } else {
            root = Some((key, original));
        }
    }
    Ok(conflicts)
}

struct ApplyProtection {
    conflicts: HashSet<PathBuf>,
    paths: ProtectedPaths,
    has_relative: bool,
    missing_inventory_skips: bool,
}

fn protected_paths(document: &PersistedPlan) -> Result<ApplyProtection, String> {
    let invocation = &document.body.invocation;
    let inventory = invocation.inventory_options.skipped_paths.as_deref();
    let paths = invocation
        .scanner_options
        .skipped_paths
        .iter()
        .chain(inventory.unwrap_or_default())
        .map(Path::new);
    let has_relative = paths.clone().any(|path| !path.is_absolute());
    let paths = ProtectedPaths::new(paths)
        .map_err(|error| format!("cannot resolve saved skip paths: {error}"))?;
    Ok(ApplyProtection {
        conflicts: conflicting_paths(&document.body.plan.entries)?,
        paths,
        has_relative,
        missing_inventory_skips: inventory.is_none(),
    })
}

impl ApplyProtection {
    fn skip_reason(&self, entry: &PersistedPlanEntry) -> Option<String> {
        let path = Path::new(&entry.snapshot.path);
        if self.conflicts.contains(path) {
            return Some("overlapping entries in saved plan; regenerate the plan".into());
        }
        // A relative exclusion saved by an older version has no recorded base
        // directory. Two relative paths still resolve against the same base;
        // an absolute deletion cannot safely be compared to that exclusion.
        if self.has_relative && path.is_absolute() {
            return Some("saved skip paths are not absolute; rebuild the plan from the original working directory".into());
        }
        match self.paths.overlapping(path) {
            Ok(Some(path)) => Some(format!("overlaps configured skip path {}", path.display())),
            Ok(None) if self.missing_inventory_skips && entry.snapshot.path_kind == "directory" => {
                Some("saved plan has no inventory skip record; rebuild it before deleting directories".into())
            }
            Ok(None) => None,
            Err(error) => Some(format!("cannot recheck configured skips: {error}")),
        }
    }
}

fn protected_entry(
    entry: &PersistedPlanEntry,
    protected: &Result<ApplyProtection, String>,
) -> Option<ApplyEntryResult> {
    if entry.action != "delete" || entry.requires_confirmation {
        return None;
    }
    let reason = match protected {
        Ok(protection) => protection.skip_reason(entry)?,
        Err(error) => error.clone(),
    };
    Some(ApplyEntryResult::new(
        entry.snapshot.path.clone(),
        entry.action.clone(),
        ApplyEntryStatus::SkipStalePlan,
        entry.snapshot.size_bytes,
        format!("skip_stale_plan: {reason}"),
    ))
}
