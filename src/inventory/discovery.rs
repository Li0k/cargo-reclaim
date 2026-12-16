//! Discover auxiliary Cargo artifacts in one sorted walk per target. Fingerprint
//! anchors may live anywhere, while deps/incremental are profile-specific.
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use super::fingerprint::{FingerprintIndex, cargo_hash_suffix};
use super::foundation::{InventoryOptions, inventory_read_error, is_configured_skipped};
use super::stale_deps::append_stale_deps_candidates;
use super::stale_incremental::append_stale_incremental_candidates;
use crate::error::ReclaimResult;
use crate::model::TargetEvidence;
use crate::path_safety::DirectoryKey;
use crate::planner::{PlannerCandidate, TargetContext};
use crate::policy::PolicyKind;

pub(crate) fn append_discovered_candidates(
    root: &Path,
    evidence: &TargetEvidence,
    context: &TargetContext,
    options: &InventoryOptions,
    keep_rustc_hashes: &[u64],
    candidates: &mut Vec<PlannerCandidate>,
) -> ReclaimResult<()> {
    let mut walk = Discovery {
        root,
        options,
        delete_roots: candidates
            .iter()
            .filter(|c| PolicyKind::is_default_removable_class(c.artifact_class))
            .map(|c| c.snapshot.path.as_path())
            .collect(),
        seen: HashMap::new(),
        fingerprints: FingerprintIndex::new(keep_rustc_hashes),
        deps: Vec::new(),
        incremental: Vec::new(),
    };
    walk.visit(Path::new(""), Searches::ALL)?;
    let Discovery {
        fingerprints,
        deps,
        incremental,
        ..
    } = walk;
    fingerprints.append(root, evidence, context, options, candidates)?;
    append_stale_deps_candidates(
        root,
        evidence,
        context,
        options,
        keep_rustc_hashes,
        candidates,
        deps,
    )?;
    append_stale_incremental_candidates(root, evidence, context, options, candidates, incremental)
}

struct Discovery<'a> {
    root: &'a Path,
    options: &'a InventoryOptions,
    delete_roots: HashSet<&'a Path>,
    seen: HashMap<DirectoryKey, Searches>,
    fingerprints: FingerprintIndex,
    deps: Vec<PathBuf>,
    incremental: Vec<PathBuf>,
}

// When following aliases, an earlier visit may have pruned only one search
// (e.g. a delete root hides matches but must not hide fingerprint anchors).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Searches {
    anchors: bool,
    matches: bool,
    deps: bool,
    incremental: bool,
}

impl Searches {
    const ALL: Self = Self {
        anchors: true,
        matches: true,
        deps: true,
        incremental: true,
    };

    fn enter(&mut self, seen: &mut Self) {
        for (active, visited) in [
            (&mut self.anchors, &mut seen.anchors),
            (&mut self.matches, &mut seen.matches),
            (&mut self.deps, &mut seen.deps),
            (&mut self.incremental, &mut seen.incremental),
        ] {
            *active &= !*visited;
            *visited |= *active;
        }
    }
}

impl Discovery<'_> {
    fn visit(&mut self, relative: &Path, mut search: Searches) -> ReclaimResult<()> {
        let path = self.root.join(relative);
        if is_configured_skipped(&path, self.options) {
            return Ok(());
        }
        let metadata = fs::symlink_metadata(&path).map_err(|e| inventory_read_error(&path, e))?;
        let metadata = if metadata.is_symlink() {
            if !self.options.follow_symlinks {
                return Ok(());
            }
            fs::metadata(&path).map_err(|e| inventory_read_error(&path, e))?
        } else {
            metadata
        };

        search.matches &= !self.delete_roots.contains(path.as_path());
        if search.matches {
            self.fingerprints.consider(relative, metadata.is_file());
        }
        if !metadata.is_dir() {
            return Ok(());
        }
        if search.anchors {
            self.fingerprints.anchor(relative, &path)?;
        }
        if let Some(kind) = profile_child(relative) {
            if search.deps && kind == "deps" {
                self.deps.push(relative.to_owned());
                search.deps = false;
            }
            if search.incremental && kind == "incremental" {
                self.incremental.push(relative.to_owned());
                search.incremental = false;
            }
        }

        let key =
            DirectoryKey::new(&path, &metadata).map_err(|e| inventory_read_error(&path, e))?;
        search.enter(self.seen.entry(key).or_default());
        if search == Searches::default() {
            return Ok(());
        }

        let mut children = Vec::new();
        for entry in fs::read_dir(&path).map_err(|e| inventory_read_error(&path, e))? {
            let entry = entry.map_err(|e| inventory_read_error(&path, e))?;
            let name = entry.file_name();
            // Directory enumeration already identifies most regular files.
            // Only a hashed name can match. Unknown types use the full check.
            if entry.file_type().is_ok_and(|kind| kind.is_file())
                && (!search.matches || cargo_hash_suffix(Some(&name)).is_none())
            {
                continue;
            }
            children.push(name);
        }
        children.sort_unstable();
        for name in children {
            self.visit(&relative.join(name), search)?;
        }
        Ok(())
    }
}

fn profile_child(path: &Path) -> Option<&OsStr> {
    let mut parts = path.iter().rev();
    let child = parts.next()?;
    let profile = parts.next()?.to_str()?;
    if profile.is_empty() || profile.contains('.') {
        return None;
    }
    if let Some(triple) = parts.next()
        && (triple.to_str()?.matches('-').count() < 2 || parts.next().is_some())
    {
        return None;
    }
    Some(child)
}
