use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

mod common;

use serde_json::Value;

#[test]
fn plan_command_prints_dry_run_summary_and_entries() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_summary")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::create_dir_all(temp.path().join("target/doc"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    fs::write(temp.path().join("target/doc/index.html"), b"docs")?;

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("cargo-reclaim plan dry-run"));
    assert!(stdout.contains("dry-run only; no files were deleted or modified"));
    assert!(stdout.contains("policy: balanced"));
    assert!(stdout.contains("entries: 2"));
    assert!(stdout.contains("inventoried bytes: 7"));
    assert!(stdout.contains("estimated delete candidate bytes: 3"));
    assert!(stdout.contains("delete\tincremental\t"));
    assert!(stdout.contains("preserve\tdocs\t"));
    assert!(contains_path_fragment(&stdout, "target/debug/incremental"));
    assert!(contains_path_fragment(&stdout, "target/doc"));
    assert!(String::from_utf8(output.stderr)?.is_empty());
    Ok(())
}

#[test]
fn plan_and_apply_preserve_a_directory_containing_a_skip() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_nested_skip")?;
    write_manifest(temp.path())?;
    let protected = temp.path().join("target/debug/build/sample/out/keep");
    let sibling = temp.path().join("target/debug/build/sample-sibling");
    fs::create_dir_all(protected.parent().expect("protected parent"))?;
    fs::create_dir_all(&sibling)?;
    fs::write(&protected, b"protected")?;
    fs::write(sibling.join("rebuilt"), b"abc")?;
    let plan_path = temp.path().join("plan.json");

    let plan = common::cargo_reclaim_command(temp.path())
        .current_dir(temp.path())
        .args([
            "plan",
            "--skip",
            "target/debug/build/sample/out/keep",
            "--save-plan",
        ])
        .arg(&plan_path)
        .arg(".")
        .output()?;
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let stdout = String::from_utf8(plan.stdout)?;
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("preserve\tbuild_scripts\t")
                && contains_path_fragment(line, "debug/build/sample\t")
                && line.contains("overlaps configured skip path")),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("delete\tbuild_scripts\t")
                && contains_path_fragment(line, "debug/build/sample-sibling\t"))
    );

    let output = common::cargo_reclaim_command(temp.path())
        .current_dir(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .args(["--yes", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&protected)?, b"protected");
    assert!(!sibling.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn plan_and_edited_saved_apply_protect_skips_through_an_alias() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_skip_alias")?;
    write_manifest(temp.path())?;
    let target = temp.path().join("target");
    let package = target.join("debug/build/sample");
    let protected = package.join("out/keep");
    let sibling = package.with_file_name("sample-sibling");
    fs::create_dir_all(protected.parent().unwrap())?;
    fs::create_dir_all(&sibling)?;
    fs::write(&protected, b"protected")?;
    fs::write(sibling.join("rebuilt"), b"old script")?;
    let link = temp.path().join("alias");
    std::os::unix::fs::symlink(&target, &link)?;
    let alias = link.join("debug/build/sample/out/keep");
    assert_eq!(alias.canonicalize()?, protected);

    let plan_path = temp.path().join("alias.json");
    let plan = command_json(
        temp.path(),
        &[
            "plan",
            temp.path().to_str().unwrap(),
            "--skip",
            alias.to_str().unwrap(),
            "--save-plan",
            plan_path.to_str().unwrap(),
        ],
    )?;
    let row = entry_at(&plan, &package);
    assert_eq!(row["action"], "preserve");
    assert!(
        row["policy_reason"]
            .as_str()
            .unwrap()
            .contains("overlaps configured skip")
    );
    assert_eq!(entry_at(&plan, &sibling)["action"], "delete");

    let save = plan_path.to_str().unwrap();
    command_json(
        temp.path(),
        &[
            "edit-plan",
            "--plan",
            save,
            "--select",
            package.to_str().unwrap(),
        ],
    )?;
    let dry = command_json(temp.path(), &["apply", "--plan", save])?;
    assert_eq!(entry_at(&dry, &package)["status"], "skip_stale_plan");
    assert_eq!(entry_at(&dry, &sibling)["status"], "would_delete");
    let applied = command_json(temp.path(), &["apply", "--plan", save, "--yes"])?;
    assert_eq!(entry_at(&applied, &package)["status"], "skip_stale_plan");
    assert_eq!(entry_at(&applied, &sibling)["status"], "deleted");
    assert_eq!(fs::read(protected)?, b"protected");
    Ok(())
}

#[cfg(unix)]
#[test]
fn case_aliases_match_missing_exclusion_ancestors_and_existing_files() -> Result<(), Box<dyn Error>>
{
    let temp = TestTemp::new("cli_skip_case")?;
    write_manifest(temp.path())?;
    let target = temp.path().join("target");
    let package = target.join("debug/build/sample");
    let existing = package.join("existing");
    let file = target.join("debug/deps/libdemo-0123456789abcdef.rlib");
    fs::create_dir_all(&package)?;
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(&existing, b"keep if package is protected")?;
    fs::write(&file, b"keep if alias is to this file")?;

    let upper_package = package.with_file_name("SAMPLE");
    let upper_file = file.with_file_name("LIBDEMO-0123456789ABCDEF.RLIB");
    let aliases = upper_package.is_dir();
    assert_eq!(aliases, upper_file.is_file());
    let missing = upper_package.join("not-created/out/keep");
    assert!(!missing.exists());

    let saved = temp.path().join("case.json");
    let save = saved.to_str().unwrap();
    let plan = command_json(
        temp.path(),
        &[
            "plan",
            temp.path().to_str().unwrap(),
            "--skip",
            missing.to_str().unwrap(),
            "--skip",
            upper_file.to_str().unwrap(),
            "--save-plan",
            save,
        ],
    )?;
    let action = if aliases { "preserve" } else { "delete" };
    assert_eq!(entry_at(&plan, &package)["action"], action);
    assert_eq!(entry_at(&plan, &file)["action"], action);
    command_json(
        temp.path(),
        &[
            "edit-plan",
            "--plan",
            save,
            "--select",
            package.to_str().unwrap(),
            file.to_str().unwrap(),
        ],
    )?;
    let dry = command_json(temp.path(), &["apply", "--plan", save])?;
    let status = if aliases {
        "skip_stale_plan"
    } else {
        "would_delete"
    };
    assert_eq!(entry_at(&dry, &package)["status"], status);
    assert_eq!(entry_at(&dry, &file)["status"], status);
    assert!(existing.exists());
    assert!(file.exists());
    Ok(())
}

#[test]
fn mixed_cargo_layout_keeps_new_units_and_reclaims_legacy_build_outputs()
-> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_mixed_cargo_layout")?;
    write_manifest(temp.path())?;
    let target = temp.path().join("target");
    let unit = target.join("debug/build/sample/0123456789abcdef");
    fs::create_dir_all(unit.join("fingerprint"))?;
    fs::create_dir_all(unit.join("out"))?;
    let library = unit.join("out/libsample.rlib");
    fs::write(&library, b"new output")?;
    let legacy = target.join("debug/build/sample-fedcba9876543210");
    fs::create_dir_all(legacy.join("out"))?;
    fs::write(legacy.join("out/source"), b"old script output")?;
    let plan_path = temp.path().join("mixed.json");
    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--save-plan"])
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("preserve\tunknown\t")
                && contains_path_fragment(line, "debug/build/sample\t")
                && line.contains("Cargo unit-based build layout"))
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("delete\tbuild_scripts\t")
                && contains_path_fragment(line, "debug/build/sample-fedcba9876543210\t"))
    );

    let output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .args(["--yes", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&library)?, b"new output");
    assert!(!legacy.exists());
    Ok(())
}

#[test]
fn json_reports_unsupported_layout_for_an_entire_cross_target() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_cross_new_layout")?;
    write_manifest(temp.path())?;
    let target = temp.path().join("target");
    // A build script run unit is a v2 marker too, even without rustc output.
    fs::create_dir_all(
        target.join("aarch64-apple-darwin/ci-release/build/sample/0123456789abcdef/run"),
    )?;
    let output = common::cargo_reclaim_command(temp.path())
        .args([
            "plan",
            "--policy",
            "aggressive",
            "--whole-target",
            "delete",
            "--json",
        ])
        .arg(temp.path())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(doc["totals"]["delete_candidate_count"], 0);
    assert_eq!(doc["entries"][0]["action"], "preserve");
    assert_eq!(doc["entries"][0]["artifact_class"], "whole_target");
    assert_eq!(
        doc["entries"][0]["policy_reason"],
        "Cargo unit-based build layout is not supported for cleanup"
    );
    Ok(())
}

#[test]
fn explicit_cross_target_profile_selection_cannot_bypass_unit_layout_guard()
-> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_cross_profile_apply")?;
    write_manifest(temp.path())?;
    let target = temp.path().join("target");
    let profile = target.join("aarch64-apple-darwin/debug");
    let output = profile.join("build/sample/0123456789abcdef/out/libsample.rlib");
    let sibling = target.join("debug/build/sample-fedcba9876543210/out/rebuilt");
    let skip = target.join("debug/deps/libprotected-0123456789abcdef.rlib");
    for file in [&output, &sibling, &skip] {
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, b"contents")?;
    }
    let saved = temp.path().join("layout.json");
    let save = saved.to_str().unwrap();
    let plan = command_json(
        temp.path(),
        &[
            "plan",
            temp.path().to_str().unwrap(),
            "--skip",
            skip.to_str().unwrap(),
            "--save-plan",
            save,
        ],
    )?;
    let row = entry_at(&plan, &profile);
    assert_eq!(row["action"], "preserve");
    assert_eq!(row["artifact_class"], "unknown");
    assert!(
        row["policy_reason"]
            .as_str()
            .unwrap()
            .contains("Cargo unit-based build layout")
    );

    command_json(
        temp.path(),
        &[
            "edit-plan",
            "--plan",
            save,
            "--select",
            profile.to_str().unwrap(),
        ],
    )?;
    let dry = command_json(temp.path(), &["apply", "--plan", save])?;
    let row = entry_at(&dry, &profile);
    assert_eq!(row["status"], "skip_stale_plan");
    assert!(
        row["reason"]
            .as_str()
            .unwrap()
            .contains("Cargo unit-based build layout")
    );

    let applied = command_json(temp.path(), &["apply", "--plan", save, "--yes"])?;
    assert_eq!(entry_at(&applied, &profile)["status"], "skip_stale_plan");
    assert_eq!(fs::read(output)?, b"contents");
    assert_eq!(fs::read(skip)?, b"contents");
    assert!(!sibling.exists());
    Ok(())
}

fn command_json(root: &Path, args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let output = common::cargo_reclaim_command(root)
        .args(args)
        .arg("--json")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn entry_at<'a>(document: &'a Value, path: &Path) -> &'a Value {
    let spelling = path.to_str().unwrap();
    document["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"] == spelling || row["snapshot"]["path"] == spelling)
        .unwrap_or_else(|| panic!("no entry for {spelling} in {document}"))
}

#[test]
fn nested_target_owns_its_outputs_for_each_root_order_and_apply() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("nested_owner")?;
    let outer = temp.path().join("outer");
    let inner = outer.join("custom-output");
    for root in [&outer, &inner] {
        fs::create_dir_all(root.join("debug/incremental"))?;
        fs::write(root.join(".rustc_info.json"), "{}")?;
        fs::write(root.join("debug/incremental/item"), "abc")?;
    }
    let binary = inner.join("debug/runner");
    fs::write(&binary, "output")?;
    let other = outer.join("debug/runner");
    fs::write(&other, "parent")?;
    let a = outer.to_str().unwrap();
    let b = inner.to_str().unwrap();
    let save = temp.path().join("plan.json");
    let save = save.to_str().unwrap();
    let child = command_json(temp.path(), &["plan", b])?;
    let reference = entry_at(&child, &binary);
    assert_eq!(reference["artifact_class"], "final_executable");
    assert_eq!(reference["action"], "preserve");
    assert_eq!(child["totals"]["total_bytes"], 11);
    for roots in [vec![a], vec![a, b], vec![b, a]] {
        let mut args = vec!["plan", "--policy", "balanced", "--whole-target", "off"];
        args.extend(roots);
        let plan = command_json(temp.path(), &args)?;
        assert_eq!(plan["totals"]["total_bytes"], 22, "{plan}");
        assert_eq!(plan["totals"]["delete_candidate_bytes"], 6);
        assert_eq!(entry_at(&plan, &other)["action"], "preserve");
        for e in child["entries"].as_array().unwrap() {
            let matched: Vec<_> = plan["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["snapshot"]["path"] == e["snapshot"]["path"])
                .collect();
            assert_eq!(matched, [e]);
        }
    }
    let plan = command_json(temp.path(), &["plan", a, b, "--save-plan", save])?;
    for execute in [false, true] {
        let mut args = vec!["apply", "--plan", save];
        if execute {
            args.push("--yes");
        }
        let report = command_json(temp.path(), &args)?;
        assert_eq!(
            report["totals"]["entry_count"],
            plan["totals"]["entry_count"]
        );
        assert_eq!(
            report["totals"][if execute {
                "applied_count"
            } else {
                "would_delete_count"
            }],
            2,
            "{report}"
        );
        assert_eq!(
            entry_at(&report, &binary)["status"],
            "not_planned_for_deletion"
        );
        assert_eq!(fs::read(&binary)?, b"output");
        assert_eq!(fs::read(&other)?, b"parent");
    }
    assert!(!inner.join("debug/incremental").exists());
    assert!(!outer.join("debug/incremental").exists());
    Ok(())
}

#[test]
fn enclosing_aggregate_cannot_remove_a_nested_target() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("nested_aggregate")?;
    let root = temp.path().join("outer");
    let aggregate = root.join("debug/build/pkg");
    let child = aggregate.join("out/nested");
    let sibling = root.join("debug/build/sibling");
    fs::create_dir_all(child.join("debug"))?;
    fs::create_dir_all(&sibling)?;
    fs::write(root.join(".rustc_info.json"), "{}")?;
    fs::write(child.join(".rustc_info.json"), "{}")?;
    fs::write(sibling.join("obj"), "obj")?;
    let binary = child.join("debug/app");
    fs::write(&binary, "exe")?;
    let save = temp.path().join("saved.json");
    let save = save.to_str().unwrap();
    let path = root.to_str().unwrap();
    let plan = command_json(temp.path(), &["plan", path, "--save-plan", save])?;
    assert_eq!(entry_at(&plan, &binary)["action"], "preserve");
    assert_eq!(entry_at(&plan, &sibling)["action"], "delete");
    assert!(
        plan["skipped_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["path"] == aggregate.to_str().unwrap() && s["reason"] == "nested_target")
    );
    let whole = command_json(temp.path(), &["plan", path, "--whole-target", "confirm"])?;
    assert_eq!(whole["entries"].as_array().unwrap().len(), 1);
    assert_eq!(entry_at(&whole, &child)["action"], "requires_confirmation");
    let report = command_json(temp.path(), &["apply", "--plan", save, "--yes"])?;
    assert_eq!(report["totals"]["applied_count"], 1, "{report}");
    assert!(!sibling.exists());
    assert_eq!(fs::read(binary)?, b"exe");
    Ok(())
}

#[test]
fn recent_child_write_still_guards_old_parent_candidates() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("nested_recent")?;
    let root = temp.path().join("outer");
    let inner = root.join("child");
    let cache = root.join("debug/incremental");
    fs::create_dir_all(&cache)?;
    fs::write(cache.join("item"), "old")?;
    fs::write(root.join(".rustc_info.json"), "{}")?;
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86400);
    for path in [
        cache.join("item"),
        cache.clone(),
        root.join(".rustc_info.json"),
    ] {
        fs::File::open(path)?.set_modified(old)?;
    }
    let args = [
        "plan",
        root.to_str().unwrap(),
        "--keep-recent-writes",
        "24h",
    ];
    let before = command_json(temp.path(), &args)?;
    assert_eq!(entry_at(&before, &cache)["action"], "delete");
    fs::create_dir_all(inner.join("debug"))?;
    fs::write(inner.join(".rustc_info.json"), "{}")?;
    fs::write(inner.join("debug/app"), "new")?;
    let after = command_json(temp.path(), &args)?;
    assert_eq!(entry_at(&after, &cache)["action"], "skip_active");
    Ok(())
}

#[test]
fn plan_command_prints_skipped_scan_paths_when_present() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_skip_diagnostics")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join(".git"))?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("skipped scan paths: 1"));
    assert!(stdout.contains("default_ignored_dir\t"));
    assert!(stdout.contains(".git"));
    assert!(stdout.contains("delete\tincremental\t"));
    Ok(())
}

#[test]
fn scan_command_supports_observe_policy() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_scan_observe")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["scan", "--policy", "observe"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("cargo-reclaim scan dry-run"));
    assert!(stdout.contains("policy: observe"));
    assert!(stdout.contains("delete candidates: 0"));
    assert!(stdout.contains("preserve\tincremental\t"));
    Ok(())
}

#[test]
fn plan_keep_recent_writes_reports_skip_active() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_keep_recent")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--keep-recent-writes", "1d"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("delete candidates: 0"));
    assert!(stdout.contains("skip_active\tincremental\t"));
    assert!(stdout.contains("keep window"));
    Ok(())
}

#[test]
fn apply_flag_is_rejected_without_deleting_anything() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_reject_apply")?;
    write_manifest(temp.path())?;

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--apply")
        .arg(temp.path())
        .output()?;

    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8(output.stderr)?.contains("dry-run plan"));
    Ok(())
}

#[test]
fn usage_errors_return_usage_exit_code() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_usage_errors")?;
    for args in [vec!["apply"], vec!["plan", "--unknown"], vec!["wat"]] {
        let output = common::cargo_reclaim_command(temp.path())
            .args(args)
            .output()?;

        assert_eq!(output.status.code(), Some(2));
    }

    Ok(())
}

#[test]
fn plan_json_outputs_single_dry_run_document() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_json")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::create_dir_all(temp.path().join("target/doc"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    fs::write(temp.path().join("target/doc/index.html"), b"docs")?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    assert!(String::from_utf8(output.stderr)?.is_empty());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(!stdout.contains("dry-run only"));
    let document: Value = serde_json::from_str(&stdout)?;

    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["command"], "plan");
    assert_eq!(document["dry_run"], true);
    assert_eq!(document["policy"], "balanced");
    assert_eq!(document["totals"]["entry_count"], 2);
    assert_eq!(document["totals"]["delete_candidate_count"], 1);
    assert_eq!(document["totals"]["preserved_count"], 1);
    assert_eq!(document["totals"]["total_bytes"], 7);
    assert_eq!(document["totals"]["delete_candidate_bytes"], 3);

    let entries = document["entries"].as_array().expect("entries array");
    let incremental = entries
        .iter()
        .find(|entry| entry["artifact_class"] == "incremental")
        .expect("incremental entry");
    assert_eq!(incremental["action"], "delete");
    assert!(incremental["snapshot"]["size_bytes"].as_u64().is_some());
    assert_eq!(incremental["snapshot"]["path_kind"], "directory");
    assert_eq!(incremental["evidence"]["kind"], "project_context");
    assert_eq!(
        incremental["evidence"]["project_manifest"],
        temp.path().join("Cargo.toml").display().to_string()
    );

    let docs = entries
        .iter()
        .find(|entry| entry["artifact_class"] == "docs")
        .expect("docs entry");
    assert_eq!(docs["action"], "preserve");
    Ok(())
}

#[test]
fn plan_json_outputs_skipped_scan_path_diagnostics() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_json_skip_diagnostics")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join(".git"))?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;

    assert_eq!(document["totals"]["skipped_path_count"], 1);
    let skipped_paths = document["skipped_paths"]
        .as_array()
        .expect("skipped_paths array");
    assert_eq!(skipped_paths.len(), 1);
    assert_eq!(
        skipped_paths[0]["path"],
        temp.path().join(".git").display().to_string()
    );
    assert_eq!(skipped_paths[0]["reason"], "default_ignored_dir");
    assert!(skipped_paths[0].get("message").is_none());
    Ok(())
}

#[test]
fn plan_json_whole_target_confirm_emits_single_confirmation_entry() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_whole_target_confirm")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::create_dir_all(temp.path().join("target/doc"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    fs::write(temp.path().join("target/doc/index.html"), b"docs")?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--whole-target=confirm"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;
    let entries = document["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["artifact_class"], "whole_target");
    assert_eq!(entries[0]["action"], "requires_confirmation");
    assert_eq!(entries[0]["requires_confirmation"], true);
    assert_eq!(
        entries[0]["snapshot"]["path"],
        temp.path().join("target").display().to_string()
    );
    Ok(())
}

#[test]
fn plan_json_whole_target_delete_emits_single_delete_entry() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_whole_target_delete")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args([
            "plan",
            "--json",
            "--policy",
            "aggressive",
            "--whole-target",
            "delete",
        ])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;
    let entries = document["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["artifact_class"], "whole_target");
    assert_eq!(entries[0]["action"], "delete");
    assert_eq!(entries[0]["requires_confirmation"], false);
    Ok(())
}

#[test]
fn whole_target_delete_requires_aggressive_policy() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_whole_target_delete_balanced")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--whole-target", "delete"])
        .arg(temp.path())
        .output()?;

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8(output.stderr)?.contains("aggressive"));
    Ok(())
}

#[test]
fn config_whole_target_delete_requires_unattended_allow_flag() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_config_whole_target_gate")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let config_path = temp.path().join("reclaim.toml");
    fs::write(
        &config_path,
        r#"
version = 1
roots = ["."]

[policy]
mode = "aggressive"
whole_target = "delete"
"#,
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--config"])
        .arg(&config_path)
        .output()?;

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8(output.stderr)?.contains("allow_unattended_whole_target_delete"));
    Ok(())
}

#[test]
fn config_whole_target_delete_with_allow_flag_uses_aggressive_policy() -> Result<(), Box<dyn Error>>
{
    let temp = TestTemp::new("cli_config_whole_target_delete")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let config_path = temp.path().join("reclaim.toml");
    fs::write(
        &config_path,
        r#"
version = 1
roots = ["."]

[policy]
mode = "aggressive"
whole_target = "delete"
allow_unattended_whole_target_delete = true
"#,
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--config"])
        .arg(&config_path)
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;
    let entries = document["entries"].as_array().expect("entries array");
    assert_eq!(document["policy"], "aggressive");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["artifact_class"], "whole_target");
    assert_eq!(entries[0]["action"], "delete");
    Ok(())
}

#[test]
fn plan_json_reports_recent_write_skip_active() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_json_recent")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--keep-recent-writes=1d"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(document["totals"]["delete_candidate_count"], 0);
    assert_eq!(document["totals"]["preserved_count"], 1);
    assert_eq!(document["entries"][0]["action"], "skip_active");
    Ok(())
}

#[test]
fn scan_json_preserves_command_and_observe_policy() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_scan_json")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["scan", "--json", "--policy", "observe"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(document["command"], "scan");
    assert_eq!(document["policy"], "observe");
    assert_eq!(document["entries"][0]["action"], "preserve");
    assert_eq!(document["totals"]["delete_candidate_count"], 0);
    Ok(())
}

#[test]
fn json_reports_weak_name_only_confirmation_shape() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_json_weak")?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--allow-name-only-targets"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout)?;
    let entry = &document["entries"][0];
    assert_eq!(entry["action"], "requires_confirmation");
    assert_eq!(entry["requires_confirmation"], true);
    assert_eq!(entry["evidence"]["kind"], "weak_name_only");
    assert_eq!(entry["evidence"]["matched_name"], "target");
    Ok(())
}

#[test]
fn plan_save_plan_writes_persisted_document() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_save_plan")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let plan_path = temp.path().join("saved-plan.json");

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg("--expires-in")
        .arg("30m")
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    assert!(
        temp.path()
            .join("target/debug/incremental/cache.bin")
            .is_file()
    );
    let persisted: Value = serde_json::from_slice(&fs::read(&plan_path)?)?;
    assert_eq!(persisted["schema_version"], 2);
    assert!(
        persisted["id"]
            .as_str()
            .expect("plan id string")
            .starts_with("sha256:")
    );
    assert_eq!(persisted["invocation"]["command"], "plan");
    assert_eq!(persisted["invocation"]["policy"], "balanced");
    assert_eq!(persisted["interactive_selection_modified"], false);
    assert_eq!(
        persisted["expires_at"]["unix_seconds"]
            .as_u64()
            .expect("expires_at unix_seconds")
            - persisted["created_at"]["unix_seconds"]
                .as_u64()
                .expect("created_at unix_seconds"),
        30 * 60
    );
    // Entries are dictionary-encoded on disk, so assert on the decoded document.
    let decoded = cargo_reclaim::load_plan_from_path(&plan_path)?;
    assert_eq!(decoded.body.plan.entries[0].artifact_class, "incremental");
    Ok(())
}

#[test]
fn save_plan_records_recent_write_keep_window() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_save_recent_plan")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let plan_path = temp.path().join("saved-plan.json");

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .args(["--keep-recent-writes", "30m"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let persisted: Value = serde_json::from_slice(&fs::read(&plan_path)?)?;
    assert_eq!(
        persisted["invocation"]["planner_options"]["recent_write_keep_window_seconds"],
        30 * 60
    );
    // A user-saved plan keeps every entry so `edit-plan` can still reselect them.
    let decoded = cargo_reclaim::load_plan_from_path(&plan_path)?;
    assert_eq!(decoded.body.plan.entries[0].action, "skip_active");
    assert!(decoded.body.plan.active_skips.is_empty());
    Ok(())
}

#[test]
fn save_plan_records_keep_days_and_keep_size() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_save_keep_plan")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let plan_path = temp.path().join("saved-plan.json");

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .args([
            "--keep-days",
            "2",
            "--keep-size",
            "3B",
            "--keep-rustc-hash",
            "7",
            "--keep-rustc-hash=8",
        ])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let persisted: Value = serde_json::from_slice(&fs::read(&plan_path)?)?;
    assert_eq!(
        persisted["invocation"]["planner_options"]["recent_write_keep_window_seconds"],
        2 * 24 * 60 * 60
    );
    assert_eq!(
        persisted["invocation"]["planner_options"]["keep_size_bytes"],
        3
    );
    assert_eq!(
        persisted["invocation"]["planner_options"]["keep_rustc_hashes"],
        serde_json::json!([7, 8])
    );
    let decoded = cargo_reclaim::load_plan_from_path(&plan_path)?;
    assert_eq!(decoded.body.plan.entries[0].action, "skip_active");
    Ok(())
}

#[test]
fn save_plan_records_config_provenance() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_save_config_plan")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let config_path = temp.path().join("reclaim.toml");
    fs::write(
        &config_path,
        r#"
version = 1
roots = ["."]

[policy]
mode = "observe"
"#,
    )?;
    let plan_path = temp.path().join("saved-plan.json");

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--config")
        .arg(&config_path)
        .arg("--save-plan")
        .arg(&plan_path)
        .output()?;

    assert!(output.status.success());
    let persisted: Value = serde_json::from_slice(&fs::read(&plan_path)?)?;
    assert_eq!(persisted["invocation"]["policy"], "observe");
    assert_eq!(
        persisted["invocation"]["config_path"],
        config_path.display().to_string()
    );
    assert_eq!(persisted["invocation"]["config_version"], 1);
    Ok(())
}

#[test]
fn foreground_sweep_uses_configured_age_and_saves_its_provenance() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_configured_sweep_age")?;
    write_manifest(temp.path())?;
    let profile = temp.path().join("target/debug");
    fs::create_dir_all(&profile)?;
    let now = SystemTime::now();
    let recent = profile.join("too_young");
    let old = profile.join("old_enough");
    for (file, days) in [(&recent, 7), (&old, 21)] {
        fs::write(file, b"binary")?;
        fs::File::options()
            .write(true)
            .open(file)?
            .set_modified(now - std::time::Duration::from_secs(days * 86400))?;
    }
    let before = command_json(
        temp.path(),
        &["plan", temp.path().to_str().unwrap(), "--policy", "sweep"],
    )?;
    assert_eq!(entry_at(&before, &recent)["action"], "delete");
    assert_eq!(entry_at(&before, &old)["action"], "delete");

    let config = temp.path().join("reclaim.toml");
    fs::write(
        &config,
        "version = 1\n[policy]\nmode = \"sweep\"\n[planner]\nsweep_older_than = \"14d\"\n",
    )?;
    let saved = temp.path().join("sweep-plan.json");
    let plan = command_json(
        temp.path(),
        &[
            "plan",
            temp.path().to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "--save-plan",
            saved.to_str().unwrap(),
        ],
    )?;
    assert_eq!(entry_at(&plan, &recent)["action"], "preserve");
    assert_eq!(entry_at(&plan, &old)["action"], "delete");
    let document = cargo_reclaim::load_plan_from_path(&saved)?;
    assert_eq!(
        document
            .body
            .invocation
            .planner_options
            .sweep_older_than_seconds,
        Some(14 * 86400)
    );
    Ok(())
}

#[test]
fn json_usage_errors_write_structured_stderr() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_plan_json_usage_errors")?;
    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--unknown", "--json"])
        .output()?;

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(stderr["command"], "cargo-reclaim");
    assert_eq!(stderr["error"]["kind"], "usage");
    assert!(
        stderr["error"]["message"]
            .as_str()
            .expect("message")
            .contains("unknown option")
    );
    assert_eq!(stderr["exit_code"], 2);
    Ok(())
}

#[test]
fn json_output_can_be_combined_with_save_plan() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_json_save_plan")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;
    let plan_path = temp.path().join("saved-plan.json");

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json", "--save-plan"])
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout: Value = serde_json::from_slice(&output.stdout)?;
    let persisted: Value = serde_json::from_slice(&fs::read(&plan_path)?)?;
    assert_eq!(stdout["command"], "plan");
    assert_eq!(persisted["invocation"]["command"], "plan");
    assert_eq!(stdout["entries"][0]["artifact_class"], "incremental");
    let decoded = cargo_reclaim::load_plan_from_path(&plan_path)?;
    assert_eq!(decoded.body.plan.entries[0].artifact_class, "incremental");
    Ok(())
}

#[test]
fn save_plan_flags_are_restricted_to_explicit_plan_saves() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_save_plan_reject")?;
    let plan_path = temp.path().join("saved-plan.json");

    for args in [
        vec!["scan", "--save-plan"],
        vec!["plan", "--expires-in", "30m"],
        vec![
            "plan",
            "--save-plan",
            plan_path.to_str().expect("plan path utf-8"),
            "--expires-in",
            "0s",
        ],
    ] {
        let output = common::cargo_reclaim_command(temp.path())
            .args(args)
            .arg(temp.path())
            .output()?;
        assert_eq!(output.status.code(), Some(2));
    }

    let missing_path = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--save-plan"])
        .output()?;
    assert_eq!(missing_path.status.code(), Some(2));

    Ok(())
}

#[test]
fn apply_validates_explicit_plan_without_deleting_files() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_validate")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .output()?;

    assert!(apply_output.status.success());
    assert!(artifact.is_file());
    let stdout = String::from_utf8(apply_output.stdout)?;
    assert!(stdout.contains("cargo-reclaim apply validation"));
    assert!(stdout.contains("validation only; no files were deleted or modified"));
    assert!(stdout.contains("would delete: 1"));
    assert!(stdout.contains("would delete bytes: "));
    Ok(())
}

#[test]
fn apply_json_reports_validation_without_deleting_files() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_json")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .arg("--json")
        .output()?;

    assert!(apply_output.status.success());
    assert!(artifact.is_file());
    let document: Value = serde_json::from_slice(&apply_output.stdout)?;
    assert_eq!(document["command"], "apply");
    assert_eq!(document["dry_run"], true);
    assert_eq!(document["totals"]["would_delete_count"], 1);
    assert!(document["totals"]["would_delete_bytes"].as_u64().is_some());
    assert_eq!(document["entries"][0]["status"], "would_delete");
    Ok(())
}

#[test]
fn apply_yes_executes_revalidated_plan() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_yes")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .arg("--yes")
        .output()?;

    assert!(apply_output.status.success());
    assert!(!artifact.exists());
    let stdout = String::from_utf8(apply_output.stdout)?;
    assert!(stdout.contains("cargo-reclaim apply execution"));
    assert!(stdout.contains("deleted: 1"));
    assert!(stdout.contains("delete failures: 0"));
    assert!(stdout.contains("deleted\tdelete\t"));
    Ok(())
}

#[test]
fn apply_yes_json_reports_execution() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_yes_json")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .args(["--yes", "--json"])
        .output()?;

    assert!(apply_output.status.success());
    assert!(!artifact.exists());
    let document: Value = serde_json::from_slice(&apply_output.stdout)?;
    assert_eq!(document["command"], "apply");
    assert_eq!(document["dry_run"], false);
    assert_eq!(document["totals"]["applied_count"], 1);
    assert_eq!(document["totals"]["applied_bytes"], 3);
    assert_eq!(document["totals"]["failed_count"], 0);
    assert_eq!(document["entries"][0]["status"], "deleted");
    assert_eq!(document["entries"][0]["deleted_bytes"], 3);
    Ok(())
}

#[test]
fn apply_reports_stale_skip_after_target_changes() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_stale")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());
    fs::write(&artifact, b"changed")?;

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .output()?;

    assert!(apply_output.status.success());
    let stdout = String::from_utf8(apply_output.stdout)?;
    assert!(stdout.contains("stale skips: 0"));
    assert!(stdout.contains("would delete: 1"));
    Ok(())
}

#[test]
fn apply_yes_reports_stale_skip_without_deleting_changed_path() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_yes_stale")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());
    fs::write(&artifact, b"changed")?;

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .arg("--yes")
        .output()?;

    assert!(apply_output.status.success());
    assert!(!artifact.exists());
    let stdout = String::from_utf8(apply_output.stdout)?;
    assert!(stdout.contains("stale skips: 0"));
    assert!(stdout.contains("deleted: 1"));
    Ok(())
}

#[test]
#[cfg(unix)]
fn apply_yes_exits_nonzero_when_delete_fails() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;

    let temp = TestTemp::new("cli_apply_yes_failed")?;
    write_manifest(temp.path())?;
    let artifact_dir = temp.path().join("target/debug/incremental");
    fs::create_dir_all(artifact_dir.join("session"))?;
    fs::write(artifact_dir.join("session/cache.bin"), b"abc")?;
    let plan_path = temp.path().join("saved-plan.json");

    let plan_output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--save-plan")
        .arg(&plan_path)
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());

    fs::set_permissions(&artifact_dir, fs::Permissions::from_mode(0o555))?;
    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .arg("--yes")
        .output()?;
    fs::set_permissions(&artifact_dir, fs::Permissions::from_mode(0o755))?;

    assert_eq!(apply_output.status.code(), Some(1));
    assert!(artifact_dir.is_dir());
    let stdout = String::from_utf8(apply_output.stdout)?;
    assert!(stdout.contains("delete failures: 1"));
    assert!(stdout.contains("delete_failed"));
    Ok(())
}

#[test]
fn apply_requires_explicit_plan_path_and_rejects_last_alias() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_requires_plan_path")?;
    for args in [
        vec!["apply"],
        vec!["apply", "--json"],
        vec!["apply", "last"],
        vec!["apply", "--plan", "last"],
    ] {
        let output = common::cargo_reclaim_command(temp.path())
            .args(args)
            .output()?;
        assert_eq!(output.status.code(), Some(2));
    }

    Ok(())
}

#[test]
fn ignore_option_suppresses_target_entries_end_to_end() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_ignore")?;
    write_manifest(temp.path())?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .arg("plan")
        .arg("--ignore")
        .arg(temp.path().join("target"))
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("entries: 0"));
    assert!(!stdout.contains("target/debug/incremental"));
    Ok(())
}

#[test]
fn allow_name_only_targets_surfaces_confirmation_entries_end_to_end() -> Result<(), Box<dyn Error>>
{
    let temp = TestTemp::new("cli_allow_name_only")?;
    fs::create_dir_all(temp.path().join("target/debug/incremental"))?;
    fs::write(
        temp.path().join("target/debug/incremental/cache.bin"),
        b"abc",
    )?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--allow-name-only-targets"])
        .arg(temp.path())
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("requires_confirmation\tincremental\t"));
    Ok(())
}

#[test]
#[cfg(unix)]
fn follow_symlinks_option_includes_symlinked_project_end_to_end() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;

    let temp = TestTemp::new("cli_follow_symlink")?;
    let real = temp.path().join("real");
    fs::create_dir(&real)?;
    write_manifest(&real)?;
    fs::create_dir_all(real.join("target/debug/incremental"))?;
    fs::write(real.join("target/debug/incremental/cache.bin"), b"abc")?;
    let linked = temp.path().join("linked");
    symlink(&real, &linked)?;

    let output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--follow-symlinks"])
        .arg(&linked)
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("target/debug/incremental"));
    Ok(())
}

#[test]
fn apply_rejects_dry_run_report_with_actionable_guidance() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_report_rejected")?;
    write_manifest(temp.path())?;
    let artifact = temp.path().join("target/debug/incremental/cache.bin");
    fs::create_dir_all(artifact.parent().expect("artifact parent"))?;
    fs::write(&artifact, b"abc")?;

    // `plan --json` emits a dry-run report, not an executable plan document.
    let plan_output = common::cargo_reclaim_command(temp.path())
        .args(["plan", "--json"])
        .arg(temp.path())
        .output()?;
    assert!(plan_output.status.success());
    let report_path = temp.path().join("report.json");
    fs::write(&report_path, &plan_output.stdout)?;

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&report_path)
        .arg("--yes")
        .output()?;

    assert!(!apply_output.status.success());
    assert!(artifact.is_file(), "report must not be executed as a plan");
    let stderr = String::from_utf8(apply_output.stderr)?;
    assert!(
        stderr.contains("dry-run report"),
        "expected report-format diagnosis, got: {stderr}"
    );
    assert!(
        stderr.contains("--save-plan"),
        "expected guidance toward --save-plan, got: {stderr}"
    );
    assert!(
        !stderr.contains("encode"),
        "load failure must not be reported as an encode error: {stderr}"
    );
    assert!(
        !stderr.contains("missing field"),
        "raw serde error must not leak to the user: {stderr}"
    );
    Ok(())
}

#[test]
fn apply_rejects_unrecognized_plan_document() -> Result<(), Box<dyn Error>> {
    let temp = TestTemp::new("cli_apply_unrecognized")?;
    let bogus_path = temp.path().join("bogus.json");
    fs::write(&bogus_path, br#"{"hello":"world"}"#)?;

    let apply_output = common::cargo_reclaim_command(temp.path())
        .args(["apply", "--plan"])
        .arg(&bogus_path)
        .arg("--yes")
        .output()?;

    assert!(!apply_output.status.success());
    let stderr = String::from_utf8(apply_output.stderr)?;
    assert!(
        stderr.contains("plan document"),
        "expected a plan-document diagnosis, got: {stderr}"
    );
    assert!(
        !stderr.contains("encode"),
        "load failure must not be reported as an encode error: {stderr}"
    );
    Ok(())
}

fn write_manifest(path: &Path) -> Result<(), Box<dyn Error>> {
    fs::write(path.join("Cargo.toml"), "[package]\nname = \"sample\"\n")?;
    Ok(())
}

fn contains_path_fragment(text: &str, fragment: &str) -> bool {
    text.replace("\\\\", "/")
        .replace('\\', "/")
        .contains(fragment)
}

struct TestTemp {
    path: PathBuf,
}

impl TestTemp {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "cargo_reclaim_{name}_{}_{}",
            std::process::id(),
            unique
        ));
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTemp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
