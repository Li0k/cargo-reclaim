"""Record one private, auditable result per Cargo target. Defaults to validation."""
import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path

# Limit the example to known intermediate classes, even if policy defaults change.
INTERMEDIATES = {
    "build_scripts", "deps_output", "stale_deps", "fingerprint", "fingerprint_group_intermediate",
    "incremental", "stale_incremental", "tmp", "dep_info", "object_metadata",
}


def invoke(row, stage, args, output):
    # Keep stdout even when apply exits nonzero after a partial failure.
    row.update(stage=stage, exit_code=None, stderr_tail="")
    with output.open("xb") as stdout, tempfile.TemporaryFile() as stderr:
        try:
            result = subprocess.run(args, stdout=stdout, stderr=stderr, timeout=180)
            row["exit_code"] = result.returncode
        finally:
            stderr.seek(max(0, stderr.tell() - 4096))
            row["stderr_tail"] = stderr.read().decode("utf-8", "replace")
    if result.returncode:
        raise ValueError(f"{stage} exited with {result.returncode}")
    return json.loads(output.read_bytes())


def guard(root, before, preview):
    if not os.path.samestat(before, root.stat()) or root.resolve(strict=True) != root:
        return "target changed while planning"
    for entry in preview["entries"]:
        if entry["action"] != "delete":
            continue
        path = Path(entry["snapshot"]["path"])
        if entry["artifact_class"] not in INTERMEDIATES:
            return "unexpected artifact class"
        if entry["requires_confirmation"] or root not in path.parents:
            return "unconfirmed or out-of-root deletion"
        if path.resolve(strict=True) != path:
            return "candidate passes through a symlink"
        if entry["artifact_class"] == "tmp" and path.is_dir() and any(path.iterdir()):
            return "nonempty temporary directory"
    return None


def record(binary, root, folder, execute):
    row = dict(root=str(root), directory=folder.name, execute=execute,
               status="failed", stage="preflight", exit_code=None, stderr_tail="")
    try:
        folder.mkdir(mode=0o700)
        before = root.stat()
        if not root.is_dir():
            raise ValueError("expected a target directory")
        if root.resolve(strict=True) != root or not (root / ".rustc_info.json").is_file():
            return dict(row, status="protected_skip", reason="expected a canonical, marked root")

        plan = folder / "plan.json"
        preview = invoke(row, "plan", [
            binary, "plan", root, "--policy", "balanced", "--whole-target", "off",
            "--keep-recent-writes", "24h", "--save-plan", plan, "--json",
        ], folder / "preview.json")
        row.update(plan_id=json.loads(plan.read_bytes())["id"], inventory=preview["totals"])
        if preview["policy"] != "balanced" or not preview["dry_run"]:
            raise ValueError("unexpected planning mode")
        skips = {item["reason"] for item in preview["skipped_paths"]}
        if skips & {"read_error", "cargo_config_problem", "vanished_during_inventory"}:
            raise ValueError("incomplete scan, see preview.json")
        protected = {e["action"] for e in preview["entries"]} & {
            "skip_active", "skip_locked", "requires_confirmation"
        }
        if not preview["totals"]["delete_candidate_count"]:
            if protected or skips:
                return dict(row, status="protected_skip", reasons=sorted(protected | skips))
            return dict(row, status="zero_candidates")

        if not preview["totals"]["delete_candidate_bytes"]:
            return dict(row, status="protected_skip", reason="only zero-byte candidates")
        reason = guard(root, before, preview)
        if reason:
            return dict(row, status="protected_skip", reason=reason)
        args = [binary, "apply", "--plan", plan, "--json"]
        if execute:
            args.append("--yes")
        report = invoke(row, "apply", args, folder / "apply.json")
        if report["plan_id"] != row["plan_id"] or report["dry_run"] != (not execute):
            raise ValueError("report does not match plan or execution mode")
        totals = report["totals"]
        row["results"] = totals
        if totals["failed_count"] or len(report["entries"]) != preview["totals"]["entry_count"]:
            raise ValueError("partial or failed apply, see apply.json")
        if not totals["applied_count" if execute else "would_delete_count"]:
            return dict(row, status="protected_skip", reason="no candidate passed revalidation")
        return dict(row, status="completed")
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as error:
        return dict(row, error=str(error)[:512])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="cargo-reclaim")
    parser.add_argument("--output", type=Path, required=True, help="new private run directory")
    parser.add_argument("--execute", action="store_true", help="delete on one disposable target")
    parser.add_argument("roots", type=Path, nargs="+")
    args = parser.parse_args()
    if args.execute and len(args.roots) != 1:
        parser.error("--execute accepts exactly one disposable target")
    output = args.output.resolve()
    for root in args.roots:
        try:
            resolved = root.resolve()
        except (OSError, RuntimeError):
            # Let per-root preflight record unreadable paths and symlink loops.
            continue
        if output.is_relative_to(resolved):
            parser.error("keep reports outside scanned roots")
    output.mkdir(mode=0o700)
    failed = False
    with (output / "summary.jsonl").open("x", encoding="utf-8") as log:
        for index, root in enumerate(args.roots, 1):
            row = record(args.binary, root.absolute(), output / f"{index:04d}", args.execute)
            print(json.dumps(row), file=log, flush=True)
            failed |= row["status"] == "failed"
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
