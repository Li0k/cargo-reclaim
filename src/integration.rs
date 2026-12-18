use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::active_process::{ActiveObservationProvider, ActiveObservationScope};
use crate::cargo_layout::planned_directory_protection;
use crate::error::{ReclaimError, ReclaimResult};
use crate::inventory::append_discovered_candidates;
use crate::inventory::snapshot_path;
use crate::inventory::{InventoryOptions, planner_candidates_from_target_root_with_context};
use crate::model::{
    ArtifactClass, PathKind, Plan, PlanEntry, PlanInput, PlanSkip, PlanSkipReason, TargetEvidence,
};
use crate::path_safety::ProtectedPaths;
use crate::planner::{
    ActiveObservation, PlannerCandidate, PlannerOptions, TargetContext, WholeTargetMode,
    build_plan_with_active_observation,
};
use crate::policy::PolicyKind;
use crate::scanner::{
    ScanItem, ScanSkip, ScanSkipReason, ScannerOptions, TargetCandidateKind, scan_roots,
};

pub struct BuildPlanFromScanItemsRequest<'a, I> {
    pub input: PlanInput,
    pub policy: PolicyKind,
    pub items: I,
    pub scanner_options: &'a ScannerOptions,
    pub inventory_options: &'a InventoryOptions,
    pub planner_options: &'a PlannerOptions,
    pub active_observation: &'a ActiveObservation,
    pub now: SystemTime,
}

pub struct BuildPlanFromScanItemsWithProviderRequest<'a, I, P> {
    pub input: PlanInput,
    pub policy: PolicyKind,
    pub items: I,
    pub scanner_options: &'a ScannerOptions,
    pub inventory_options: &'a InventoryOptions,
    pub planner_options: &'a PlannerOptions,
    pub active_observation_provider: &'a P,
    pub now: SystemTime,
}

pub fn build_plan_from_roots(
    roots: impl IntoIterator<Item = impl Into<PathBuf>>,
    policy: PolicyKind,
    scanner_options: &ScannerOptions,
    inventory_options: &InventoryOptions,
) -> ReclaimResult<Plan> {
    build_plan_from_roots_with_active_observation(
        roots,
        policy,
        scanner_options,
        inventory_options,
        &PlannerOptions::default(),
        &ActiveObservation::not_attempted(),
        SystemTime::now(),
    )
}

pub fn build_plan_from_roots_with_active_observation(
    roots: impl IntoIterator<Item = impl Into<PathBuf>>,
    policy: PolicyKind,
    scanner_options: &ScannerOptions,
    inventory_options: &InventoryOptions,
    planner_options: &PlannerOptions,
    active_observation: &ActiveObservation,
    now: SystemTime,
) -> ReclaimResult<Plan> {
    let roots = roots.into_iter().map(Into::into).collect::<Vec<_>>();
    let input = PlanInput::new(roots.clone())?;
    let items = scan_roots(roots, scanner_options)?;

    build_plan_from_scan_items_with_active_observation(BuildPlanFromScanItemsRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation,
        now,
    })
}

pub fn build_plan_from_roots_with_options(
    roots: impl IntoIterator<Item = impl Into<PathBuf>>,
    policy: PolicyKind,
    scanner_options: &ScannerOptions,
    inventory_options: &InventoryOptions,
    planner_options: &PlannerOptions,
    now: SystemTime,
) -> ReclaimResult<Plan> {
    build_plan_from_roots_with_active_observation(
        roots,
        policy,
        scanner_options,
        inventory_options,
        planner_options,
        &ActiveObservation::not_attempted(),
        now,
    )
}

pub fn build_plan_from_roots_with_active_observation_provider(
    roots: impl IntoIterator<Item = impl Into<PathBuf>>,
    policy: PolicyKind,
    scanner_options: &ScannerOptions,
    inventory_options: &InventoryOptions,
    planner_options: &PlannerOptions,
    active_observation_provider: &impl ActiveObservationProvider,
    now: SystemTime,
) -> ReclaimResult<Plan> {
    let roots = roots.into_iter().map(Into::into).collect::<Vec<_>>();
    let input = PlanInput::new(roots.clone())?;
    let items = scan_roots(roots, scanner_options)?;
    let active_observation =
        active_observation_provider.observe(&active_observation_scope_from_scan_items(&items));

    build_plan_from_scan_items_with_active_observation_impl(BuildPlanFromScanItemsActiveRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation: &active_observation,
        now,
    })
}

pub fn build_plan_from_scan_items_with_active_observation_provider<I, P>(
    request: BuildPlanFromScanItemsWithProviderRequest<'_, I, P>,
) -> ReclaimResult<Plan>
where
    I: IntoIterator<Item = ScanItem>,
    P: ActiveObservationProvider,
{
    let BuildPlanFromScanItemsWithProviderRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation_provider,
        now,
    } = request;
    let items = items.into_iter().collect::<Vec<_>>();
    let scope = active_observation_scope_from_scan_items(&items);
    let active_observation = active_observation_provider.observe(&scope);

    build_plan_from_scan_items_with_active_observation_impl(BuildPlanFromScanItemsActiveRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation: &active_observation,
        now,
    })
}

pub fn build_plan_from_scan_items(
    input: PlanInput,
    policy: PolicyKind,
    items: impl IntoIterator<Item = ScanItem>,
    scanner_options: &ScannerOptions,
    inventory_options: &InventoryOptions,
) -> ReclaimResult<Plan> {
    let planner_options = PlannerOptions::default();
    let active_observation = ActiveObservation::not_attempted();

    build_plan_from_scan_items_with_active_observation(BuildPlanFromScanItemsRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options: &planner_options,
        active_observation: &active_observation,
        now: SystemTime::now(),
    })
}

pub fn build_plan_from_scan_items_with_options(
    input: PlanInput,
    policy: PolicyKind,
    items: impl IntoIterator<Item = ScanItem>,
    scanner_options: &ScannerOptions,
    inventory_options: &InventoryOptions,
    planner_options: &PlannerOptions,
    now: SystemTime,
) -> ReclaimResult<Plan> {
    let active_observation = ActiveObservation::not_attempted();

    build_plan_from_scan_items_with_active_observation(BuildPlanFromScanItemsRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation: &active_observation,
        now,
    })
}

pub fn active_observation_scope_from_scan_items(items: &[ScanItem]) -> ActiveObservationScope {
    ActiveObservationScope::from_target_contexts(items.iter().filter_map(|item| {
        let ScanItem::TargetCandidate(target_candidate) = item else {
            return None;
        };
        target_candidate.target_context.clone()
    }))
}

pub fn build_plan_from_scan_items_with_active_observation<I>(
    request: BuildPlanFromScanItemsRequest<'_, I>,
) -> ReclaimResult<Plan>
where
    I: IntoIterator<Item = ScanItem>,
{
    let BuildPlanFromScanItemsRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation,
        now,
    } = request;
    build_plan_from_scan_items_with_active_observation_impl(BuildPlanFromScanItemsActiveRequest {
        input,
        policy,
        items: items.into_iter().collect::<Vec<_>>(),
        scanner_options,
        inventory_options,
        planner_options,
        active_observation,
        now,
    })
}

struct BuildPlanFromScanItemsActiveRequest<'a> {
    input: PlanInput,
    policy: PolicyKind,
    items: Vec<ScanItem>,
    scanner_options: &'a ScannerOptions,
    inventory_options: &'a InventoryOptions,
    planner_options: &'a PlannerOptions,
    active_observation: &'a ActiveObservation,
    now: SystemTime,
}

struct InventoryRoot {
    path: PathBuf,
    evidence: TargetEvidence,
    context: TargetContext,
    parent: Option<usize>,
    children: Vec<PathBuf>,
}

fn inventory_roots(
    items: Vec<ScanItem>,
    scanner_options: &ScannerOptions,
    skipped_paths: &mut Vec<PlanSkip>,
) -> ReclaimResult<Vec<InventoryRoot>> {
    let mut root_ids = HashMap::new();
    let mut targets = Vec::new();
    for item in items {
        let target_candidate = match item {
            ScanItem::TargetCandidate(target_candidate) => target_candidate,
            ScanItem::Skipped(skip) => {
                skipped_paths.push(plan_skip_from_scan_skip(skip)?);
                continue;
            }
            ScanItem::CargoProject(_) => continue,
        };

        if target_candidate.kind != TargetCandidateKind::CargoTargetDir {
            continue;
        }

        let Some(evidence) = target_candidate.evidence else {
            continue;
        };
        if evidence.is_weak_name_only() && !scanner_options.allow_name_only_targets {
            continue;
        }

        // Index *eligible* roots before inventory. Repeated command-line roots
        // and a child listed before its parent must have the same ownership.
        let key = std::fs::canonicalize(&target_candidate.path)
            .unwrap_or_else(|_| target_candidate.path.clone());
        let std::collections::hash_map::Entry::Vacant(slot) = root_ids.entry(key) else {
            continue;
        };
        slot.insert(targets.len());
        let context = target_candidate
            .target_context
            .unwrap_or_else(|| TargetContext::new(&target_candidate.path));
        targets.push(InventoryRoot {
            path: target_candidate.path,
            evidence,
            context,
            parent: None,
            children: Vec::new(),
        });
    }

    // Each inventory stops at its immediate children. Translate boundaries
    // back to the parent's spelling even for mixed absolute/relative inputs.
    for (key, &id) in &root_ids {
        if let Some((base, &parent)) = key
            .ancestors()
            .skip(1)
            .find_map(|p| root_ids.get(p).map(|id| (p, id)))
        {
            let child = targets[parent]
                .path
                .join(key.strip_prefix(base).expect("ancestor"));
            targets[parent].children.push(child);
            targets[id].parent = Some(parent);
        }
    }
    Ok(targets)
}

fn build_plan_from_scan_items_with_active_observation_impl(
    request: BuildPlanFromScanItemsActiveRequest<'_>,
) -> ReclaimResult<Plan> {
    let BuildPlanFromScanItemsActiveRequest {
        input,
        policy,
        items,
        scanner_options,
        inventory_options,
        planner_options,
        active_observation,
        now,
    } = request;
    let mut candidates = Vec::new();
    let mut skipped_paths = Vec::new();
    let scanner_skipped_paths = &scanner_options.skipped_paths;
    let protected_paths = ProtectedPaths::new(
        scanner_skipped_paths
            .iter()
            .chain(&inventory_options.skipped_paths)
            .map(PathBuf::as_path),
    )
    .map_err(|error| ReclaimError::InventoryRead {
        path: PathBuf::from("."),
        message: format!("cannot resolve configured skips: {error}"),
    })?;
    let mut protected_entries = Vec::new();

    let targets = inventory_roots(items, scanner_options, &mut skipped_paths)?;
    let mut newest = vec![None; targets.len()];
    let mut ranges = Vec::new();
    for (i, target) in targets.iter().enumerate() {
        let root = &target.path;
        let nested = &target.children;
        let evidence = &target.evidence;
        let target_context = &target.context;
        let mut inventory_options = inventory_options.clone();
        inventory_options
            .skipped_paths
            .extend(scanner_skipped_paths.iter().cloned());

        // These exclusions belong only to this inventory and its auxiliary
        // discovery pass. Never turn them into user skips on the child plan.
        inventory_options.skipped_paths.extend_from_slice(nested);
        let start = candidates.len();
        if planner_options.whole_target_mode == WholeTargetMode::Off
            || configured_skip(&protected_paths, root)?.is_some()
        {
            let mut target_candidates = match planner_candidates_from_target_root_with_context(
                root,
                evidence.clone(),
                target_context.clone(),
                &inventory_options,
            ) {
                Ok(candidates) => candidates,
                Err(error) => {
                    if push_vanished_inventory_skip(&error, &mut skipped_paths)? {
                        continue;
                    }
                    return Err(error);
                }
            };
            match append_discovered_candidates(
                root,
                evidence,
                target_context,
                &inventory_options,
                &planner_options.keep_rustc_hashes,
                &mut target_candidates,
            ) {
                Ok(()) => {}
                Err(error) => {
                    if push_vanished_inventory_skip(&error, &mut skipped_paths)? {
                        continue;
                    }
                    return Err(error);
                }
            }
            // A child owns classification, but recent writes under it
            // still protect the surrounding target against active cleanup.
            let modified = target_candidates
                .iter()
                .filter_map(|c| c.snapshot.modified)
                .max();
            let mut owner = Some(i);
            while let Some(id) = owner {
                newest[id] = newest[id].max(modified);
                owner = targets[id].parent;
            }
            for candidate in target_candidates {
                if candidate.snapshot.path_kind == PathKind::Directory
                    && nested
                        .iter()
                        .any(|p| p.starts_with(&candidate.snapshot.path))
                {
                    // A recursive delete cannot be scoped by subtracting
                    // the child's byte count from its enclosing directory.
                    skipped_paths.push(nested_target_skip(candidate.snapshot.path)?);
                    continue;
                }
                if let Some(excluded) = configured_skip(&protected_paths, &candidate.snapshot.path)?
                {
                    protected_entries.push(PlanEntry::preserved(
                        candidate.snapshot,
                        candidate.artifact_class,
                        candidate.evidence,
                        format!("overlaps configured skip path {}", excluded.display()),
                    )?);
                } else if candidate.snapshot.path_kind == PathKind::Directory
                    && let Some((artifact_class, reason)) = planned_directory_protection(
                        &candidate.snapshot.path,
                        candidate.artifact_class,
                    )
                {
                    protected_entries.push(PlanEntry::preserved(
                        candidate.snapshot,
                        artifact_class,
                        candidate.evidence,
                        reason,
                    )?);
                } else {
                    candidates.push(candidate);
                }
            }
        } else if !nested.is_empty() {
            skipped_paths.push(nested_target_skip(root.clone())?);
            continue;
        } else {
            let snapshot = match snapshot_path(root, &inventory_options) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    if push_vanished_inventory_skip(&error, &mut skipped_paths)? {
                        continue;
                    }
                    return Err(error);
                }
            };
            if let Some((_, reason)) =
                planned_directory_protection(&snapshot.path, ArtifactClass::WholeTarget)
            {
                protected_entries.push(PlanEntry::preserved(
                    snapshot,
                    ArtifactClass::WholeTarget,
                    evidence.clone(),
                    reason,
                )?);
            } else {
                candidates.push(
                    PlannerCandidate::new(snapshot, ArtifactClass::WholeTarget, evidence.clone())
                        .with_target_context(target_context.clone()),
                );
            }
        }
        ranges.push((i, start..candidates.len()));
    }
    for (id, range) in ranges {
        for candidate in &mut candidates[range] {
            candidate.target_newest_modified = newest[id];
        }
    }

    let plan = build_plan_with_active_observation(
        input,
        policy,
        candidates,
        planner_options,
        active_observation,
        now,
    )?;
    Ok(Plan::with_skipped_paths(
        plan.input,
        plan.entries.into_iter().chain(protected_entries).collect(),
        skipped_paths,
    ))
}

fn nested_target_skip(path: PathBuf) -> ReclaimResult<PlanSkip> {
    PlanSkip::new(
        path,
        PlanSkipReason::NestedTarget,
        Some("aggregate directory contains a separately inventoried target".into()),
    )
}

fn push_vanished_inventory_skip(
    error: &ReclaimError,
    skipped_paths: &mut Vec<PlanSkip>,
) -> ReclaimResult<bool> {
    let ReclaimError::MissingInventoryPath { path } = error else {
        return Ok(false);
    };

    skipped_paths.push(PlanSkip::new(
        path.clone(),
        PlanSkipReason::VanishedDuringInventory,
        Some("path vanished while building the cleanup plan; this usually means an active build changed target contents".to_string()),
    )?);
    Ok(true)
}

fn plan_skip_from_scan_skip(skip: ScanSkip) -> ReclaimResult<PlanSkip> {
    let (reason, message) = match skip.reason {
        ScanSkipReason::DefaultIgnoredDir => (PlanSkipReason::DefaultIgnoredDir, None),
        ScanSkipReason::ConfiguredIgnoredPath => (PlanSkipReason::ConfiguredIgnoredPath, None),
        ScanSkipReason::SymlinkNotFollowed => (PlanSkipReason::SymlinkNotFollowed, None),
        ScanSkipReason::CrossFilesystem => (PlanSkipReason::CrossFilesystem, None),
        ScanSkipReason::WeakNameOnlySuppressed => (PlanSkipReason::WeakNameOnlySuppressed, None),
        ScanSkipReason::AlreadyVisited => (PlanSkipReason::AlreadyVisited, None),
        ScanSkipReason::CargoConfigUnsupported { message } => {
            (PlanSkipReason::CargoConfigUnsupported, Some(message))
        }
        ScanSkipReason::CargoConfigProblem { message } => {
            (PlanSkipReason::CargoConfigProblem, Some(message))
        }
        ScanSkipReason::ReadError { message } => (PlanSkipReason::ReadError, Some(message)),
    };

    PlanSkip::new(skip.path, reason, message)
}

fn configured_skip<'a>(
    protected_paths: &'a ProtectedPaths,
    path: &Path,
) -> ReclaimResult<Option<&'a Path>> {
    protected_paths
        .overlapping(path)
        .map_err(|error| ReclaimError::InventoryRead {
            path: path.to_path_buf(),
            message: format!("cannot recheck configured skips: {error}"),
        })
}
