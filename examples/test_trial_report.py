"""Exercise the example through the real CLI in disposable target directories."""
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("trial_report.py")
BINARY = Path(os.environ.get("CARGO_RECLAIM_BIN", SCRIPT.parents[1] / "target/debug/cargo-reclaim"))
BINARY = BINARY.resolve()


class TrialTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.old = self.target("old")
        timestamp = time.time() - 3 * 86400
        for path in [*self.old.rglob("*"), self.old]:
            os.utime(path, (timestamp, timestamp))

    def target(self, name, cache=True):
        root = self.base / name
        (root / "debug").mkdir(parents=True)
        (root / ".rustc_info.json").write_text("{}")
        (root / "debug/app").write_text("keep")
        if cache:
            (root / "debug/incremental").mkdir()
            (root / "debug/incremental/item").write_text("abc")
        return root

    def trial(self, name, *args, binary=BINARY, code=0):
        output = self.base / name
        result = subprocess.run(
            [sys.executable, SCRIPT, "--binary", binary, "--output", output, *args],
            env=dict(os.environ, TRIAL_TEST_BINARY=str(BINARY)), capture_output=True,
        )
        self.assertEqual(result.returncode, code, result.stderr)
        rows = (output / "summary.jsonl").read_text().splitlines()
        return [json.loads(line) for line in rows]

    def test_root_outcomes_and_execution(self):
        loop = self.base / "loop"
        loop.symlink_to(loop)
        rows = self.trial("dry", self.old, loop, self.target("hot"),
                          self.target("empty", cache=False), code=1)
        self.assertEqual([r["status"] for r in rows],
                         ["completed", "failed", "protected_skip", "zero_candidates"])
        self.assertEqual(rows[0]["results"]["would_delete_count"], 1)
        self.assertIn("skip_active", rows[2]["reasons"])
        self.assertTrue((self.old / "debug/incremental/item").is_file())
        row, = self.trial("live", "--execute", self.old)
        folder = self.base / "live" / row["directory"]
        report = json.loads((folder / "apply.json").read_bytes())
        self.assertEqual(row["plan_id"], json.loads((folder / "plan.json").read_bytes())["id"])
        self.assertEqual(row["plan_id"], report["plan_id"])
        self.assertFalse(report["dry_run"])
        self.assertEqual(sum(e["status"] == "deleted" for e in report["entries"]), 1)
        self.assertFalse((self.old / "debug/incremental").exists())
        self.assertEqual((self.old / "debug/app").read_text(), "keep")

    def test_failed_apply_keeps_stdout_and_bounded_diagnostics(self):
        wrapper = self.base / "fail-apply"
        wrapper.write_text("""#!/usr/bin/env python3
import os, sys
if sys.argv[1] == "plan":
    binary = os.environ["TRIAL_TEST_BINARY"]
    os.execv(binary, [binary, *sys.argv[1:]])
print('{"entries":[{"status":"delete_failed"}]}')
sys.stderr.write("x" * 6000 + "failure")
sys.exit(7)
""")
        wrapper.chmod(0o700)
        row, = self.trial("failure", self.old, binary=wrapper, code=1)
        self.assertEqual((row["status"], row["stage"], row["exit_code"]), ("failed", "apply", 7))
        self.assertEqual(len(row["stderr_tail"]), 4096)
        self.assertTrue(row["stderr_tail"].endswith("failure"))
        report = self.base / "failure" / row["directory"] / "apply.json"
        self.assertEqual(json.loads(report.read_bytes())["entries"][0]["status"], "delete_failed")


if __name__ == "__main__":
    unittest.main()
