# Record a target trial

Use Python 3.9+ and a trusted cargo-reclaim binary. Supply canonical, distinct
target directories containing `.rustc_info.json`. Choose a fresh report
directory outside the targets. Keep it private, since plans and diagnostics
contain local paths.

```sh
cargo build --locked
python3 examples/test_trial_report.py
python3 examples/trial_report.py --binary target/debug/cargo-reclaim \
  --output "$reports" "$first_target" "$second_target"
```

The default runs `plan` with `balanced`, whole-target cleanup off and a 24-hour
recent-write window. It validates eligible plans using `apply` without `--yes`.
Only use `--execute` on **one disposable target**. This adds `--yes` and can
delete files. The example has no scheduler, process watchdog or approved-root
registry. Leave any existing trial controls in place.

Read `summary.jsonl` in input order. A failed root makes the command exit
nonzero. Each row points to a numbered directory.

| Status | Meaning |
| --- | --- |
| `completed` | At least one candidate passed validation or was deleted. Check `execute` and the individual results for partial skips. |
| `zero_candidates` | The plan found no deletion candidates or protective skips. |
| `protected_skip` | A guard, planning exclusion or revalidation prevented the operation. |
| `failed` | Check the stage, error, exit code and last 4096 bytes of stderr. A null code means no command exited normally, for example on timeout. |

`plan.json` is the saved plan. `preview.json` records the policy decisions.
For attempted applies, `apply.json` retains raw per-entry results even on a
nonzero exit. Match the plan ID across files. If a process was interrupted,
stdout may be incomplete. Inspect the target before retrying a failed apply.

## Measure extra rebuilds with a control

1. Prepare two disposable copies of the same project with independent, empty
   target directories. Pin the toolchain, dependencies, flags, profile and
   features. Warm both with the same offline builds. Confirm the next builds
   are fresh. Let both age past the keep window.
2. Leave one copy untouched. Validate and then run the example with
   `--execute` on the other. Check the execution report for actual deletions.
3. On both copies, replay an unchanged build, the same declared input edit
   that forces a build script to rerun, and a downstream relink or feature
   switch A → B → A. Save `cargo build --offline --message-format=json`
   stdout and elapsed times separately for each step. Compare exit status,
   generated content and program behavior before comparing costs.
4. Count `compiler-artifact` events with `fresh: false` per step and compare
   corresponding units by package, target, profile and features. Report the
   difference from the control. Instrument the script to count actual runs,
   since Cargo can replay `build-script-executed` messages. A single build
   log cannot attribute recompilation to cleanup.
