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

## Candidates after release 0.3.6

These are options to measure, not settled changes. The draft plan is `.dev/plans/perf-rust-build-after-release.md`.

| Candidate | Measure | Needs owner approval |
| --- | --- | --- |
| `debug = "line-tables-only"` in the dev profile and `debug = false` for dependencies | Clean build time and target directory size | Through plan approval |
| One global cargo build lock across sessions | Total time for two sessions running together, with and without the lock | Through plan approval |
| sccache, and the lld or mold linker | Build time on Windows and Linux | Yes, to install |
| `jobs = -2` in `~/.cargo/config.toml` | Build time and machine responsiveness | Yes, it changes machine config outside the repository |

The cranelift backend needs a nightly toolchain and is not recommended.

## Attribution

Some ideas were informed by [jackypan1989/skills](https://github.com/jackypan1989/skills) (MIT License). The text here is original.
