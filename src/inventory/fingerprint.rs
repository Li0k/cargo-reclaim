use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::classifier::classify_target_relative_path;
use crate::error::ReclaimResult;
use crate::model::{ArtifactClass, TargetEvidence};
use crate::planner::{PlannerCandidate, TargetContext};

use super::foundation::{InventoryOptions, inventory_read_error};
use super::snapshot_target_relative_path;

pub(super) struct FingerprintIndex {
    keep_rustc_hashes: HashSet<u64>,
    hashes: HashMap<String, FingerprintHashStatus>,
    possible: Vec<PathBuf>,
}

impl FingerprintIndex {
    pub(super) fn new(keep_rustc_hashes: &[u64]) -> Self {
        Self {
            keep_rustc_hashes: keep_rustc_hashes.iter().copied().collect(),
            hashes: HashMap::new(),
            possible: Vec::new(),
        }
    }

    pub(super) fn anchor(&mut self, relative: &Path, path: &Path) -> ReclaimResult<()> {
        if is_in_fingerprint_dir(relative)
            && let Some(hash) = cargo_hash_suffix(relative.file_name())
        {
            let status = fingerprint_dir_rustc_status(path, &self.keep_rustc_hashes)?;
            self.hashes
                .entry(hash.to_owned())
                .or_default()
                .merge(status);
        }
        Ok(())
    }

    // The anchor may sort after this path, or a later anchor may protect a
    // shared hash. Defer the decision until all rustc evidence has been read.
    pub(super) fn consider(&mut self, path: &Path, is_file: bool) {
        if cargo_hash_suffix(path.file_name()).is_some()
            && (!is_file || !is_protected_file_name(path.file_name()))
            && is_group_search_location(path)
            && classify_target_relative_path(path) == ArtifactClass::Unknown
        {
            self.possible.push(path.to_owned());
        }
    }

    pub(super) fn append(
        self,
        target_root: &Path,
        evidence: &TargetEvidence,
        target_context: &TargetContext,
        options: &InventoryOptions,
        candidates: &mut Vec<PlannerCandidate>,
    ) -> ReclaimResult<()> {
        let matched_paths = self
            .possible
            .into_iter()
            .filter(|path| {
                cargo_hash_suffix(path.file_name())
                    .and_then(|h| self.hashes.get(h))
                    .is_some_and(|status| status.should_emit())
            })
            .collect::<Vec<_>>();
        if matched_paths.is_empty() {
            return Ok(());
        }
        let matched_full_paths = matched_paths
            .iter()
            .map(|p| target_root.join(p))
            .collect::<HashSet<_>>();
        candidates.retain(|candidate| !matched_full_paths.contains(&candidate.snapshot.path));
        for child_path in matched_paths {
            let snapshot = snapshot_target_relative_path(target_root, &child_path, options)?;
            candidates.push(
                PlannerCandidate::new(
                    snapshot,
                    ArtifactClass::FingerprintGroupIntermediate,
                    evidence.clone(),
                )
                .with_target_context(target_context.clone()),
            );
        }
        Ok(())
    }
}

fn is_group_search_location(child_path: &Path) -> bool {
    let components = child_path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(component) => Some(component),
            _ => None,
        })
        .collect::<Vec<_>>();

    if components.len() < 2 {
        return false;
    }

    if components
        .iter()
        .any(|component| is_group_artifact_dir(component))
    {
        return true;
    }

    is_profile_root_path(&components)
}

fn is_group_artifact_dir(component: &OsStr) -> bool {
    component == ".fingerprint"
        || component == "fingerprint"
        || component == "build"
        || component == "deps"
        || component == "native"
}

fn is_in_fingerprint_dir(child_path: &Path) -> bool {
    child_path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|parent| parent == ".fingerprint" || parent == "fingerprint")
}

fn is_profile_root_path(components: &[&OsStr]) -> bool {
    match components {
        [profile, _] => is_profile_root(profile),
        [triple, profile, _] => is_target_triple(triple) && is_profile_root(profile),
        _ => false,
    }
}

fn is_profile_root(component: &OsStr) -> bool {
    !is_group_artifact_dir(component)
        && component != "doc"
        && component != "docs"
        && component != "package"
        && component != "timings"
        && component != "cargo-timings"
        && component != "tmp"
        && component != "target"
        && component
            .to_str()
            .is_some_and(|component| !component.is_empty() && !component.contains('.'))
}

fn is_target_triple(component: &OsStr) -> bool {
    component
        .to_str()
        .is_some_and(|component| component.matches('-').count() >= 2)
}

pub(super) fn cargo_hash_suffix(file_name: Option<&OsStr>) -> Option<&str> {
    let file_name = file_name?.to_str()?;
    let name_before_extension = Path::new(file_name)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or(file_name);
    let (_, hash) = name_before_extension.rsplit_once('-')?;

    (hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hash)
}

#[derive(Debug, Clone, Copy, Default)]
struct FingerprintHashStatus {
    has_kept: bool,
    has_unkept: bool,
}

impl FingerprintHashStatus {
    fn from_rustc(rustc: u64, keep_rustc_hashes: &HashSet<u64>) -> Self {
        if keep_rustc_hashes.contains(&rustc) {
            Self {
                has_kept: true,
                has_unkept: false,
            }
        } else {
            Self {
                has_kept: false,
                has_unkept: true,
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.has_kept |= other.has_kept;
        self.has_unkept |= other.has_unkept;
    }

    fn should_emit(self) -> bool {
        // If a cargo hash appears with both kept and unkept rustc values, stay conservative
        // and skip emitting it so we do not delete a shared hash group accidentally.
        self.has_unkept && !self.has_kept
    }
}

fn fingerprint_dir_rustc_status(
    path: &Path,
    keep_rustc_hashes: &HashSet<u64>,
) -> ReclaimResult<FingerprintHashStatus> {
    let entries = fs::read_dir(path).map_err(|error| inventory_read_error(path, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| inventory_read_error(path, error))?;
        let path = entry.path();
        if path.extension().and_then(OsStr::to_str) != Some("json") {
            continue;
        }
        let contents =
            fs::read_to_string(&path).map_err(|error| inventory_read_error(&path, error))?;
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&contents) else {
            return Ok(FingerprintHashStatus::default());
        };
        return Ok(value
            .get("rustc")
            .and_then(serde_json::Value::as_u64)
            .map(|rustc| FingerprintHashStatus::from_rustc(rustc, keep_rustc_hashes))
            .unwrap_or_default());
    }

    Ok(FingerprintHashStatus::default())
}

fn is_protected_file_name(file_name: Option<&OsStr>) -> bool {
    let Some(file_name) = file_name.and_then(OsStr::to_str) else {
        return true;
    };
    let Some(extension) = Path::new(file_name).extension().and_then(OsStr::to_str) else {
        return true;
    };

    matches!(
        extension,
        "a" | "dll" | "dylib" | "exe" | "lib" | "rlib" | "rmeta" | "so" | "wasm"
    )
}
