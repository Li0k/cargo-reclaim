use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Key for cycle detection within a single walk. Never persist this key or
/// reuse it for exclusions, apply-time checks or accounting regular files.
#[derive(Debug, Eq, Hash, PartialEq)]
pub(crate) enum DirectoryKey {
    #[cfg(target_os = "macos")]
    Object(FileIdentity),
    Canonical(PathBuf),
}

impl DirectoryKey {
    pub(crate) fn new(path: &Path, metadata: &fs::Metadata) -> io::Result<Self> {
        debug_assert!(metadata.is_dir());
        // On macOS realpath walks the entire ancestor chain. We already
        // have the device and inode of the directory (after following any
        // permitted symlink). Keep canonical paths on other platforms,
        // including Linux where separate bind mounts can share an inode.
        #[cfg(target_os = "macos")]
        if metadata.ino() != 0 {
            return Ok(Self::Object((metadata.dev(), metadata.ino())));
        }
        fs::canonicalize(path).map(Self::Canonical)
    }
}

pub(crate) struct ProtectedPaths(Vec<ProtectedPath>);

struct ProtectedPath {
    absolute: PathBuf,
    resolved: PathBuf,
    #[cfg(unix)]
    existing_identity: Option<FileIdentity>,
    #[cfg(unix)]
    ancestor_identities: Vec<FileIdentity>,
}

impl ProtectedPaths {
    pub(crate) fn new<'a>(paths: impl IntoIterator<Item = &'a Path>) -> io::Result<Self> {
        paths
            .into_iter()
            .map(ProtectedPath::new)
            .collect::<io::Result<_>>()
            .map(Self)
    }

    /// Recursive deletion of an ancestor would also delete an excluded path.
    /// Canonical paths handle aliases through symlinks. On Unix compare file
    /// identity as well: on case-insensitive filesystems canonicalization
    /// does not necessarily normalize case (and case-folding would be wrong
    /// on a case-sensitive volume).
    pub(crate) fn overlapping(&self, path: &Path) -> io::Result<Option<&Path>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let absolute = std::path::absolute(path)?;
        if !has_parent_component(&absolute)
            && let Some(exclusion) = self.0.iter().find(|excluded| {
                !has_parent_component(&excluded.absolute) && overlaps(&absolute, &excluded.absolute)
            })
        {
            return Ok(Some(&exclusion.absolute));
        }
        let resolved = match fs::canonicalize(&absolute) {
            Ok(resolved) => resolved,
            // An artifact can vanish after inventory. Nothing can be removed
            // at this path without succeeding at snapshot revalidation later.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if let Some(exclusion) = self
            .0
            .iter()
            .find(|excluded| overlaps(&resolved, &excluded.resolved))
        {
            return Ok(Some(&exclusion.absolute));
        }

        #[cfg(unix)]
        {
            let identity = file_identity(&resolved)?;
            if let Some(exclusion) = self
                .0
                .iter()
                .find(|excluded| excluded.ancestor_identities.contains(&identity))
            {
                return Ok(Some(&exclusion.absolute));
            }

            if self
                .0
                .iter()
                .any(|excluded| excluded.existing_identity.is_some())
            {
                // Only an exact excluded object (not merely a common parent)
                // may protect a candidate below it.
                for ancestor in resolved.ancestors().skip(1) {
                    let identity = file_identity(ancestor)?;
                    if let Some(exclusion) = self
                        .0
                        .iter()
                        .find(|excluded| excluded.existing_identity == Some(identity))
                    {
                        return Ok(Some(&exclusion.absolute));
                    }
                }
            }
        }
        Ok(None)
    }
}

impl ProtectedPath {
    fn new(path: &Path) -> io::Result<Self> {
        let absolute = std::path::absolute(path)?;
        let (existing, canonical) = resolve_existing_prefix(&absolute)?;
        let suffix = absolute.strip_prefix(existing).map_err(io::Error::other)?;
        let resolved = if suffix.as_os_str().is_empty() {
            canonical.clone()
        } else {
            canonical.join(suffix)
        };
        #[cfg(unix)]
        let (existing_identity, ancestor_identities) = {
            let existing_identity = suffix
                .as_os_str()
                .is_empty()
                .then(|| file_identity(&canonical))
                .transpose()?;
            // Include the path the caller supplied too: removing a directory
            // containing a symlink on that route would remove the named access
            // path, even when the link's destination lives elsewhere.
            let ancestor_identities = existing
                .ancestors()
                .chain(canonical.ancestors())
                .map(file_identity)
                .collect::<io::Result<_>>()?;
            (existing_identity, ancestor_identities)
        };
        Ok(Self {
            absolute,
            resolved,
            #[cfg(unix)]
            existing_identity,
            #[cfg(unix)]
            ancestor_identities,
        })
    }
}

fn resolve_existing_prefix(path: &Path) -> io::Result<(&Path, PathBuf)> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => return Ok((ancestor, fs::canonicalize(ancestor)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if has_parent_component(path) {
                    // Missing components combined with `..` can be
                    // ambiguous after a symlink; don't guess at the intent.
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no existing skip ancestor",
    ))
}

fn has_parent_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

#[cfg(unix)]
type FileIdentity = (u64, u64);

#[cfg(unix)]
fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Leaf metadata does not reveal whether resolving its parents follows a symlink.
/// Reject redirected ancestry before validating or removing a planned path.
pub(crate) fn reject_symlink_ancestors(path: &Path) -> Result<(), String> {
    let absolute = std::path::absolute(path)
        .map_err(|error| format!("failed to resolve deletion path: {error}"))?;
    for ancestor in absolute.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(ancestor).map_err(|error| {
            format!("failed to inspect ancestor {}: {error}", ancestor.display())
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!("path ancestor {} is a symlink", ancestor.display()));
        }
        if !metadata.is_dir() {
            return Err(format!(
                "path ancestor {} is not a directory",
                ancestor.display()
            ));
        }
    }
    Ok(())
}
