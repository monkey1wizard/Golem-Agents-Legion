---
name: rust-build-times
description: Load only when the task is to diagnose or reduce slow Rust builds or slow Rust tests in this repository, such as long compile times, long test runs, a large target directory, or two sessions slowing each other down. Do not load for ordinary Rust edits, bug fixes, feature work, or routine cargo check, test, or clippy runs.
---

# Diagnose slow Rust builds and tests

Measure first. Change one thing at a time, measure again, and keep the change only if the numbers justify it.

## Take a baseline

Record the command, the commit, the platform, the cache state (clean or incremental), the wall-clock time, and whether another cargo process was running. Repeat a noisy measurement before you compare it.

### Where build time goes

`cargo build --timings` writes an HTML report to `target/cargo-timings/cargo-timing.html`. The report shows which crates take longest, which ones block others, and how many compile in parallel. The cargo guard blocks `cargo build`, so use the override.

```bash
GAL_ALLOW_BUILD=1 cargo build --timings
```

```powershell
$env:GAL_ALLOW_BUILD = "1"; cargo build --timings
```

For a clean-build number, pass an empty `--target-dir` instead of deleting `target/`. Remove that directory after the measurement.

### Type-check cost

Time `cargo check` on its own, because it is the iteration loop.

```powershell
Measure-Command { cargo check -p <crate> --message-format=short }
```

Take one run on an unchanged tree and one after a small edit in the crate you care about.

### Duplicate dependencies

`cargo tree -d` lists packages that appear in more than one version. Each extra version compiles separately. Trace who pulls it in with `cargo tree -i <package>@<version>`. Change a version only if the timings report shows that the duplicate costs real time.

## Narrow the test run

- Pick the crate and the target: `cargo test -p <crate> --test <target>`, or `--lib` for unit tests.
- Add a name filter to run part of a target: `cargo test -p <crate> --test <target> <name>`. Add `-- --exact` for one test.
- Set `RUST_TEST_THREADS=8`.
- Keep each unit at most 300 s. A longer unit counts as a failure, so split it into smaller filters or targets.
- Separate compile time from run time. `cargo test -p <crate> --no-run` compiles without running.

## Guard overrides

The hook at `.claude/hooks/cargo-guard.mjs` blocks two kinds of command and logs each block to `.claude/hooks/cargo-guard.log`. Read the log to see which wasted runs recur.

| Override | Allows | Use it when |
| --- | --- | --- |
| `GAL_ALLOW_BUILD=1` | `cargo build` | A binary is truly needed, or you are measuring build time. |
| `GAL_ALLOW_WORKSPACE=1` | `cargo test` or `cargo nextest` across the workspace or without a package or manifest path | A release check or a merge check requires the full run. |

The hook reads the command text. Put the override in the command itself: a `GAL_ALLOW_...=1` prefix in bash, or a `$env:GAL_ALLOW_...` assignment in PowerShell. A PowerShell assignment stays in that terminal session, so remove it afterwards. Wanting a faster answer is not a reason to override.

## Measured items after release 0.3.6

Each item was measured on the Windows dev machine, three runs per setting, median taken. The full record is `.dev/research/perf-rust-build-measurements.md`. The decision column equals the `Decision` line of its section.

| Item | Result | Decision |
| --- | --- | --- |
| `gal test-run` build job count | Clean build 104.26 s with `--jobs 3`, 59.53 s with cargo default jobs, 42.9% faster | keep |
| `debug = "line-tables-only"` in the dev profile and `debug = false` for dependencies | Clean build 59.70 s to 46.58 s, target dir 7.68 GB to 3.39 GB, project backtraces keep file names and lines | keep |
| `CARGO_INCREMENTAL=0` for one-shot builds | Target dir 36.1% smaller, warm-slot build 17.15 s to 33.89 s, 97.6% slower | revert |
| Job cap for two sessions compiling at once | Two builds together 53.38 s unlimited and 54.22 s at 12 jobs each, sequential 86.41 s | revert |
| rust-lld on Windows | Incremental build 8.92 s to 8.70 s, 2.5% faster | revert |

Not adopted: sccache and the mold linker. sccache reports a zero cross-worktree hit rate for Rust crates and does not cache `cargo check` or incremental builds. mold does not support the MSVC target, and Linux already defaults to rust-lld. The source is Appendix B of `.dev/plans/perf-rust-build-after-release.md`. The cranelift backend needs a nightly toolchain and is not recommended.

## Clean up stale build artifacts

Deleting build artifacts needs the owner's explicit approval first. Plan approval does not count. Ask for it each time and name what will be deleted.

Candidates in the main checkout `target/` are `debug/`, the `gal-test-bin-*` directories and `p2b-baseline/`. Never delete `target/gal-pipeline/`, which holds source worktree runtime generations. Before deleting `target/p2b-baseline/`, confirm that `.dev/state.md` of the main checkout and every worktree no longer lists `refactor-task-file-consumers` as an active plan and that no other active plan uses the directory.

After approval and before deleting, confirm that no `cargo`, `rustc`, `gal`, `rust-analyzer` or test binary process is running. Checking cargo alone is not enough, because integration tests in other worktrees use the main checkout `target/gal-test-bin-*` and `gal test-run` runs test binaries in slots directly. After deleting, run `cargo check -p gal-cli --message-format=short` in the main checkout and confirm `target/gal-pipeline/` is unchanged. The next build after deleting `target/debug/` compiles everything again.

## Attribution

Some ideas were informed by [jackypan1989/skills](https://github.com/jackypan1989/skills) (MIT License). The text here is original.
