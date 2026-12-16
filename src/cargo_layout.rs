//! Conservative guard for Cargo's unit-based build directory layout. The
//! v0.6.1 classifier was designed for the older per-artifact-type layout.

use std::fs;
use std::io;
use std::path::Path;

use crate::model::ArtifactClass;

pub(crate) const UNIT_LAYOUT_REASON: &str =
    "Cargo unit-based build layout is not supported for cleanup";

pub(crate) fn preservation_reason(layout: io::Result<bool>) -> Option<String> {
    match layout {
        Ok(true) => Some(UNIT_LAYOUT_REASON.to_string()),
        Ok(false) => None,
        Err(error) => Some(format!("cannot verify Cargo build layout: {error}")),
    }
}

/// Use the same guard before offering a directory and before executing a
/// saved plan. Path/index edits may select an unknown build, profile or
/// target-triple directory, so those aggregates also need a layout check.
pub(crate) fn directory_preservation_reason(path: &Path, class: &str) -> Option<String> {
    let layout = match class {
        "whole_target" => target_has_build_units(path),
        "build_scripts" => has_build_units(path),
        "unknown" => unknown_has_build_units(path),
        _ => return None,
    };
    preservation_reason(layout)
}

pub(crate) fn planned_directory_protection(
    path: &Path,
    class: ArtifactClass,
) -> Option<(ArtifactClass, String)> {
    let reason = directory_preservation_reason(path, class.label())?;
    let class = if class == ArtifactClass::BuildScripts {
        ArtifactClass::Unknown
    } else {
        class
    };
    Some((class, reason))
}

fn unknown_has_build_units(path: &Path) -> io::Result<bool> {
    if path.file_name().is_some_and(|name| name == "build") {
        return build_has_build_units(path);
    }
    if path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "build")
    {
        return has_build_units(path);
    }
    if profile_has_build_units(path)? {
        return Ok(true);
    }
    target_has_build_units(path)
}

/// Cargo 1.100 lays out a build unit as `build/<package>/<unit hash>/`,
/// with its output, fingerprint or build-script execution directory beneath.
/// In the old layout `build/<package>-<hash>/out` was a build-script bucket;
/// it did not have a separate intermediate hash directory.
/// See Cargo's compiler/layout.rs at 3acc79c0c841844675bc53a605922dbfc441e750.
fn has_build_units(package_dir: &Path) -> io::Result<bool> {
    if !is_directory(package_dir)? {
        return Ok(false);
    }
    for child in fs::read_dir(package_dir)? {
        let child = child?;
        if !child.file_name().to_str().is_some_and(|name| {
            name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) || !child.file_type()?.is_dir()
        {
            continue;
        }
        let unit = child.path();
        // A partially completed unit may have only its output directory.
        if is_directory(&unit.join("fingerprint"))?
            || is_directory(&unit.join("run"))?
            || is_directory(&unit.join("out"))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whole-target requests can cover host profiles as well as profiles under an
/// explicit target. Probe the two expected depths, never a recursive inventory.
fn target_has_build_units(target_root: &Path) -> io::Result<bool> {
    if !is_directory(target_root)? {
        return Ok(false);
    }
    for child in fs::read_dir(target_root)? {
        let child = child?;
        if !child.file_type()?.is_dir() {
            continue;
        }
        let path = child.path();
        if profile_has_build_units(&path)? {
            return Ok(true);
        }
        for subdir in fs::read_dir(path)? {
            let subdir = subdir?;
            if subdir.file_type()?.is_dir() && profile_has_build_units(&subdir.path())? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn profile_has_build_units(profile: &Path) -> io::Result<bool> {
    build_has_build_units(&profile.join("build"))
}

fn build_has_build_units(build: &Path) -> io::Result<bool> {
    if !is_directory(build)? {
        return Ok(false);
    }
    for package in fs::read_dir(build)? {
        let package = package?;
        if package.file_type()?.is_dir() && has_build_units(&package.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
