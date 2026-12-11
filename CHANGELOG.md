# Changelog

All notable changes to GAL are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The public repository receives a curated snapshot rather than a per-commit
mirror, so this file — not the auto-generated GitHub release notes — is the
authoritative record of what changed in each release.

## [Unreleased]

## [0.3.8] - 2026-12-11

### Added

- `--host opencode` runs host-subagent attempts. The attempt verifies the child session from `opencode session export`, and it always starts the subagent with the inherited model. `gal pipeline-preflight` fails when the `opencode` executable is not on `PATH`, and the session binding for `opencode` reports unavailable.
- `gal pipeline-preflight --host-mode thin|strict` selects the host-subagent mode for one run. `claude` defaults to `thin`, where one implement attempt per task implements, self-checks, and leaves the commit and the TEST entry to the orchestrator, and every other host defaults to `strict`, which keeps per-phase dispatch.
- `--host copilot` runs host-subagent attempts. The attempt verifies the subagent from the orchestrator session's `events.jsonl`, and it always starts the subagent with the inherited model. `gal pipeline-preflight` fails when `copilot` is not on `PATH`, where on Windows `copilot.exe`, `copilot.cmd`, and `copilot.ps1` all count, and the session binding for `copilot` reports unavailable.
- `--host agy` runs host-subagent attempts with Antigravity CLI only. The attempt verifies the child conversation and its parent transcript, and it always starts the subagent with the inherited model. `gal pipeline-preflight --host agy` fails when the `agy` executable is not on `PATH`, or when `ANTIGRAVITY_LS_VERSION` does not start with `cli-`.
- Check Rust comments with `gal comment-gate`. Errors block: a malformed allow marker (C0), a file header longer than one line (C1), a divider (C2), development history (C3), and a pointer to a specification document (C4). Warnings never block and appear only for changed lines. A `comment-lint-allow <rules>: <reason>` line before a comment skips the listed rules. The pre-commit hook runs the gate only when `.dev/project.md` lists `gal comment-gate` among the verification commands.
- Change the tier of an open host attempt by repeating the open with `--tier` and `--tier-reason`. The update succeeds only while the attempt is open and the worktree HEAD and working tree are unchanged since the open. Each update adds one line to `<attempt>.tier-updates.ndjson`. Finalize review and one-shot routes refuse the update.
- Follow a running `gal test-run` in `progress.json` beside `run.json`. The run also prints `TEST_RUN_PROGRESS: done=<n> total=<m>` after the selection and after each heartbeat line.
- Full-mode `gal finalize-check` prints on stderr a start line and a duration line for each gate step, a `<done>/<total>` line while the tests run, and a `FINALIZE_UNIT_FAIL` line when a unit ends without a pass. `gal test-run` reports the same event as `TEST_RUN_UNIT_FAIL`. Stdout and the receipt keep their format.
- Declare checks for paths that no Cargo target compiles in the `pathChecks` array of the `gal:authoritative-check` block in `.dev/project.md`. Each entry has `paths`, `command`, and an optional `os` list. `gal test-run` runs the commands of every entry that holds a changed path, in place of an `unclassified-path` issue. On another platform, the path gets a note instead. When the declared checks run for every changed file under `tools/writing/`, the documentation checks run too, in place of the scope gap for a changed checker.
- `gal usage criterion-result` accepts an inline `source_output` object with `command`, `output`, and `result` for `orchestrator-check` rows. The command publishes the output as evidence. `source_output` cannot be combined with `evidence_refs` or `source_evidence_sha256`.

### Changed

- Finalize review dispatch follows one order, and `Review Independence: DEGRADED_SAME_RUNTIME` is retired. An invalid AUDITOR route stops finalize review. A host-subagent pin that names a host runs host-subagent, even when a valid AUDITOR route exists. A valid AUDITOR route runs routed. When neither holds, `gal pipeline --phase finalize-review` exits non-zero. The finalize check rejects `DEGRADED_SAME_RUNTIME`.
- Every `gal test-run` on one machine shares one capacity budget, kept as one lock file per slot in `~/.gal/state/test-run-capacity`. A test unit takes one slot, and a build takes every slot. If that directory cannot be written, the run falls back to its own scope, and the `TEST_RUN_CAPACITY` line and `run.json` report the fallback. A run reads its capacity once, when it starts.
- A wait for the operation lock or the run lock ends with an error after 60 seconds. After 2 seconds, and then every 10 seconds, the command prints the lock file and the seconds waited on stderr.
- The two-argument `gal pipeline-clean` refuses while an operation of the run has no end record. It prints the `gal usage end` command for each such operation.
- When a worktree is removed, the finalize archive keeps a read-only copy of the bound `gal` executable at `<git-common-dir>/gal/retained-bin/<sha256>/`. Receipt checks read that copy after the worktree is gone.
- A handoff to the bound `gal` executable streams its output while the command runs.
- An IMPLEMENT-origin fix round that changed allowlisted files passes when the task boundary check passes in the same process.
- The converge check skips files in a plan directory that `gal` did not write, and reports them as an advisory finding.
- `gal refresh` no longer writes opencode agents for orchestrated-only roles, and removes the ones that an earlier version wrote.
- The run archive and the scope walk use all CPU cores.

### Removed

- GAL core no longer ships a copy of Anthropic's `skill-creator` skill. Install your own copy if you build skills.

### Fixed

- `gal test-run` no longer reports `unclassified-path` for a file inside a package directory that no target compiles, such as a fixture that a test reads at run time. The test targets whose sources name the file or its directory run. When no source names it, every test target of the package runs, and `run.json` records the fallback. HTML under `.dev/` and Markdown under `.github/` count as documentation.
- `gal test-run` passes the diff range of the run to each documentation and path check command in `GAL_TEST_RUN_BASE` and `GAL_TEST_RUN_HEAD`. `tools/writing/check-recurring.mjs` reads that range when it gets no range option. Before, it compared the head with the local `main` branch, so two clones of one commit could give different results. A path check now also runs for a changed path that a Cargo target owns, and a path that a check holds no longer stays an `unclassified-path` issue from the precheck. A `pathChecks` command that starts a shell is now a malformed entry, because the regression runner refuses a shell as the program of a unit.
- `gal finalize-check` mode detection handles jj and detached HEAD states. A jj default workspace with commits that `main` lacks is refused with two ways out. A jj workspace without a git HEAD gets a message to run `jj commit` or `jj new`. A detached-HEAD worktree is no longer reported as already on `main`.
- A finalize gate that is stopped from outside leaves a failed `gate-run` receipt and a started-round record. Before this fix, it left no record, and an earlier passing receipt stayed at the receipt path.
- A direct `gal pipeline <prompt> --phase <phase>` call follows the host-subagent pin of the preflight receipt.
- A host subagent that starts in a subdirectory of the worktree can close its attempt.
- A new Decisions row or Status line in the prompt no longer makes an open host attempt fail at close.
- Finalize review refuses `--tier` and `--tier-reason` with a usage error before any attempt starts. A routed finalize review also refuses `--close`.
- A task **Files** entry can name a root file with an unknown extension in the `./go.mod` form, and every gate accepts it.
- `gal test-run` skips a selected test case that the current platform does not compile, instead of reporting `zero-cases`.
- `gal test-run` prints a line on stderr when its root is not a git worktree.
- `gal comment-gate` runs in a repository that has no commit.

## [0.3.7] - 2026-12-03

### Added

- End each pipeline run with one evidence ZIP at `.dev/reports/evidences/<UTC end time>__<plan>__<run-or-entry-ID>.zip`. A run ends at `goal-verified`, at `design-defect`, or when the owner abandons a resumable stop. `gal pipeline-handback-check` publishes and verifies the ZIP, then removes only the records of that run that the ZIP lists.
- Archive an ended run on request with `gal finalize-check <prompt> --archive --boundary pipeline-terminal`. Pass `--run <run-id>` after an interruption, add `--abandon` when the owner abandons a resumable stop, or pass `--entry-operation <root-op-id>` for a refused preflight chain.
- Read the run of a pipeline that already archived itself with `gal finalize-check <plan-or-prompt> --retired-run`. The command writes nothing and prints a `run_id:` line or `retired_run: none`.
- Record each new or changed claim in `README.md` or English `docs/` in a claims table at `.dev/plans/<slug>.claims.md`. `gal test-run` reports a `claims-table` issue for each changed line that the table does not cover, and the finalize review compares only the claims rows that need it.
- Decide task-stage AUDIT from the task `**Risk**` field. A missing or unknown value requires AUDIT, and so do `security`, `data-migration`, `concurrency`, and `public-api`. `**Risk**: none` skips AUDIT unless a task File is under a Protected Path, Protected Paths cannot be read, a task File names no directory, or `PROSE_AUDIT: required` applies to an English document in the task.
- Set the capacity of one `gal test-run` run with the `testRun` object in `~/.gal/config/config.json`. `unitCapacity` defaults to `max(min(n, 3), n / 3)` CPU slots for `n` logical CPUs, and `memoryMib` defaults to 512 MiB per slot. The `install-gal` skill can set both values after you consent.
- Finalize a branch that carries two or more plans together. Git decides the members. The members share one round ledger and one three-round limit, and the review of each member excludes the commits of the other members. `BLOCKER finalize-multi-plan-invalid` stops finalize when the members cannot finalize together.
- Check that the tested pair is still current before the merge into the integration branch with `gal finalize-check <prompt> --landing-ready`. Use the same `--scope` as the merge step. A stale pair stops with `BLOCKER finalize-landing-stale`.

### Changed

- `gal refining-check` fails for every unchecked task with a missing or unknown `**Risk**` value.
- In task mode, `gal test-run` selects only the tests whose code reads a changed non-Rust input file, such as a file that `include_str!` reads. A changed input with no test reader is recorded and left to finalize round 1.
- `gal prompt-check` fails on an execution prompt over 256 KiB. `gal pipeline-preflight` and the converge check stop on an execution prompt over 1 MiB.
- `gal pipeline-clean <plan-or-prompt>` with two arguments refuses a scope with a bound or unknown run association and prints the required archive commands.
- The workspace build of `gal test-run` no longer sets a fixed `--jobs` cap.

### Fixed

- The `gal test-run` build key now covers the commit of the build source and its dirty state. A different commit, including one that changes only documents, causes a new build.
- `gal test-run` selection classifies Markdown under `.claude/` as documentation.

## [0.3.6] - 2026-11-29

### Added

- Select, build, and run tests with `gal test-run`. Choose `--mode task`, `--mode affected`, or `--mode failures`. Each run writes one `run.json` record, prints `TEST_RUN: <path>`, and exits 1 with a complete issue list when any unit has a problem.
- `gal test-run` runs a compile-free precheck before the build and reports every precheck issue at once. Sequential and concurrent runs of one code version share one build and one bounded test capacity budget.
- Limit each test case unit and command unit to 300 seconds, including setup and cleanup. A unit over the limit is a `timeout` issue, and a failed case does not stop the other units.
- Reuse passing test results across worktrees through a shared test evidence index. A unit is cited instead of launched only when its recorded inputs, toolchain, and environment still match.
- Query recorded task evidence without building or launching tests with `gal test-run --mode task --evidence-only`.
- Add documentation check units to any diff that changes a path listed in `documentation.paths`. A documentation-only task advances on verified documentation evidence, and finalize selects documentation commands by the same rule.
- Count finalize test runs in a round ledger that survives restarts and `gal pipeline-clean`. A plan gets at most three rounds, and `BLOCKER finalize-rounds-exhausted` or `BLOCKER finalize-rounds-ledger-invalid` stops finalize for human intervention.
- Finalize review reads a bounded raw evidence view that the full gate writes. The view holds the bound selection, the non-test commands, the test units by round, and the diff without workflow state files.
- Resend a malformed phase result to the same role up to two times, and dispatch an executor failure again to the same role up to two times. Neither consumes a retry attempt.
- Add the `format-repair` and `gal-defect` handback decisions. They report an exhausted format resend or an executor failure that redispatch could not resolve.
- Recover an interrupted guarded regression or an IMPLEMENT `--fix` round that never launched with the paired `--recover-attempt` and `--recovery-evidence` options. GAL creates exactly one successor and refuses a second request.
- Abandon a host attempt that lost its prompt-writer lease, its receipt lease, or both with `--abandon --recover-missing-leases`.
- Record pin history when a host or dispatch mode changes within one run. Each attempt is judged by the pin in effect at its start. `gal pipeline-preflight --record-prior-pin --effective-until` records an earlier pin of an existing run for owner recovery.
- Quickfix changes to Protected Paths require an independent architect review through `gal quickfix-run --arch-review` before commit.
- `gal planning-check` rejects non-Mermaid plan diagrams unless one `diagram-format` marker quotes the owner's explicit request for another format.
- Document how to turn off Antigravity auto-updates in the setup guide.

### Changed

- The pipeline TEST entry takes its result from `gal test-run --mode task`. A retry runs in failures mode against the previous record and dispatches no TESTER while the run reports an issue.
- Finalize full mode no longer runs the declared whole-suite `cargo test` command. Round 1 runs the tests of the changed packages, their workspace consumers, and each task's Acceptance commands, and reuses TEST results that still match the HEAD tree.
- Finalize runs the whole suite only when the diff changes `Cargo.lock`, a toolchain file, the root `Cargo.toml`, or the Cargo config, or when `GAL_FINALIZE_FULL_SUITE=1` is set. Rounds 2 and 3 run only the earlier failures plus the tests the fix affects.
- Finalize runs every selected test without fail-fast and lists all failures in one `finalize-failure-list` row. Non-test commands that do not compile are limited to 300 seconds, and each whole-suite unit is limited to 1800 seconds.
- `gal quickfix-run` runs declared `cargo test` commands through the test engine. The open step reproduces failures from `refs/gal/last-good`, and the close step rechecks those units plus the units the fix affects.
- Task file sets come only from the task's **Files** field. Boundary checks, criterion freeze, and evidence capture share one parser, and a rejected field names the task, the plan line, and the form.
- Run every declared Cargo regression once in declared order before TESTER and record each run. A regression result is reused only when its operation record matches exactly.
- Parse Cargo Acceptance commands with one finite grammar. A declaration needs exactly one workspace or package scope, and unsupported flags are refused.
- Judge host-subagent TEST and AUDIT results with the same rules as routed attempts.
- A pipeline operation stays open through checkpoints and retries and ends only on a true pipeline termination.
- Each public release snapshot builds on the previous public `main`, so clones of the public repository can pull new releases without a force update.

### Fixed

- Test selection now covers build script inputs, `cfg`-gated code, deleted functions, module-level and proc-macro changes, and paths that only a build script owns. Every selected unit ends with a result or an issue.
- Bounded test units receive the toolchain environment that Cargo supplies and use a short Cargo target directory on long Windows worktree paths.
- A timed-out test unit's whole process tree is stopped through a Job Object on Windows and a process group elsewhere.
- An `agy` attempt killed at its timeout keeps its timeout state when its session evidence is incomplete, so `gal dispatch` reports the right stage.
- Block the archive while a finalize operation is open. A `pipeline-clean` archive closes only its own plan scope, and main closes out only from a verified worktree proof of the same run.
- Archive finalize review attempts, abandoned review attempts, and superseded snapshots. Archive verification checks the recorded source versions instead of the current files.
- `gal pipeline-preflight` refuses a closed plan scope before writing anything.
- Gate receipts and evidence capture apply to the resolved target plan scope, and tracked receipt paths are refused before any gate effect.
- Finalize binds the declared integration branch instead of a moving `main` tip, and accepts CRLF line endings in source snapshots and `project.md`.
- Accept a fullwidth colon after a path in the **Files** field, and report one preflight row for one **Files** error.
- Parse escaped pipes in Verification Map cells.
- Plan prompt lines that GAL writes no longer contain prose semicolons.

## [0.3.5] - 2026-11-14

### Added

- Run a standalone task with `gal invoke --executor <id>`. Set the model and effort for that call with `--model` and `--effort`. Supported pipeline and finalize-review calls also accept routing overrides for a single attempt.
- Add the `blast-radius`, `benchmark-checklist`, `formal-verification`, and `correct` skills for tracing affected consumers, reviewing benchmark evidence, checking state machines, and preventing recurring mistakes.

### Changed

- Replace `gal dev-apply` with `gal refresh`. Refresh deploys the contract embedded in the running binary and checks the GAL executable on `PATH` before a shared deployment. Use `gal refresh --root <path>` for an isolated deployment.
- Remove the `planLanguage` setting. Planning and research use the language specified in the request, then the detected request language, then English. `gal doctor` flags the retired key.
- Before dispatching TEST, run each declared full regression command once per task commit and reuse its result. TEST and AUDIT receipts report command durations.
- TEST and AUDIT stop with `workdir-changed` when a worker changes the worktree. A task can use one host TEST attempt after a routed TEST times out or changes the worktree.
- Publish the public snapshot from a local maintainer checkout. Public GitHub Actions runs tests and builds before signing and publishing release assets.

### Fixed

- Validate `hostSubagentModels` against the model catalogs available to Codex CLI and Claude Code. When the host catalog is missing, pass the configured model to the host.
- An invalid `hostSubagentModels` entry falls back only for its own host and tier. `OPEN` emits a `HOST_SUBAGENT_WARNING:` line when it uses that fallback.
- Preserve accepted prerequisites when a pipeline changes executor or dispatch mode. Routed attempts that predate a host pin remain valid as prior evidence.
- Allow TEST to start after unrelated ancestor changes when the task files are unchanged. Identify linked worktrees through Git and require a clean checkout only when entry recovery needs a merge.
- Clean up isolated red-proof worktrees after the tester stops, retain the probe and receipt, and share build output between the two test checkouts. On Windows, the TESTER guidance specifies how to run probe commands without opening console windows.
- Use the declared verdict fields for guarded TEST and AUDIT. Enforce Markdown boundaries in source-plan checks and resolve acceptance scope for new files in directories that do not exist yet.

## [0.3.4] - 2026-10-29

### Added

- `$gal-quickfix` repairs a small failing check without a plan file or finalize, on Claude Code and Codex. Defaults are 3 changed files, 50 changed lines, and 2 attempts per failing command set. It cannot touch Protected Paths or dependency files, or run beside an active pipeline.
- `gal quickfix-run`, `gal quickfix-check`, and `gal quickfix-hook` open, scope-check, and close an attempt. Commit and merge each need owner confirmation. The Stop hook is projected to Claude Code and Codex when `quickfix.hook` is `true`, which defaults to `false`.
- Plans carry a verification map. `pipeline-preflight` refuses to issue a pin without a valid one, and finalize requires an L4 trust boundary and guard preservation result.
- A design defect stops the pipeline at a guarded design stop, and handback binds round and security evidence.
- Pipeline entry repairs known plan format shapes losslessly and publishes the repair transactionally. A strict typed parser now reads plan tasks.
- `planning-check` gains a diagram-orientation gate for top-down Mermaid flowcharts. The plan template is rewritten into five producer-neutral zones.
- Host-subagent attempts recover after a crash. Recovery needs owner approval and confirmation that the old subagent has stopped.

### Changed

- Host-subagent implement phases default to `light`, test phases use one tier lower, and audit phases use at least `standard`. A failed attempt raises `light` to `standard`. Further failures never raise it to `deep` automatically. Tier selection uses accepted pipeline logs and ignores task content.
- Subagent spawn messages give the spec path and scope, and limit final replies to 15 lines.
- Host-subagent finalize review inherits the model by default and records that model-tier policy was not applied.
- Documentation is updated, with Japanese and Traditional Chinese translations.

### Fixed

- Host-subagent close and cleanup failures keep recovery state when writes may have occurred.
- Handback checks dispatch evidence against the latest attempt for each task phase and the preflight pin. Missing evidence fails closed, and routed evidence is validated without live routing.
- Malformed task bullets fail closed for every parser prefix, and fenced lists no longer enter task extraction.
- Quickfix close is bound to the open-time `HEAD` and working-tree snapshot. Quickfix commits include removed files.
- `pipeline-preflight` accepts `#file:` references, `naming-gate` skips Git submodule links, and host-subagent model overrides accept `gpt-5.6-sol`.

## [0.3.3] - 2026-10-21

### Added

- Usage accounting for pipeline runs. `gal usage collect` stores usage observations and quota snapshots for a run, `gal usage report` reads the stored records, and `gal usage assess` records a separate, versioned judgment. Records are append-only, usage is priced from owner-supplied rate sets, and reports show account capacity separately.
- Dispatch now captures usage on every terminal path and normalizes the native usage of each executor, including the headless `agy` usage shape. When an executor reports usage that cannot be mapped, the dispatch log records an explicit capability gap.
- Host-subagent dispatch mode. `gal pipeline-preflight` accepts `--dispatch <routed|host-subagent>`, `--host <claude|codex>`, and `--host-session` to pin the dispatch mode, the host, and the orchestrator session for a run. Each host attempt is recorded as a durable open and close transaction, Claude and Codex sessions are verified, and the model, effort, and tier of each turn are checked against the host model policy.
- Guarded host resume with exact recovery, and guarded retry handoffs that are written and resolved on test and audit verdicts.
- `gal dev-apply` is a maintainer command that renders and projects a GAL source checkout into the local GAL. It never replaces the installed binary.

### Changed

- Finalization validates the host finalize review inside close.
- Documentation now matches the code for setup, configuration, workflows, projection, integrations, security, contributing, the glossary, and the architecture decision records. The runtime-lane and crash-recovery flowcharts were redrawn, and the translations are stamped against their English sources.

### Fixed

- Boundary repair rounds now protect the task scope, prefer the implement handoff, and constrain formatters in both task allowlist forms.
- `pipeline-handback-check` now consumes only goal-backward receipts, and boundary-widening receipts continue in the guarded submit entry.
- Guarded resume now fails closed on phases it does not handle and dispatches implement fix mode for the guarded fix phase.
- Child bindings can share a run and carry their task, and host child usage is collected when the host attempt closes.
- Codex host attempt IDs are valid subagent names, and Codex subagents are verified by agent path and task message. Claude session references that are not identifiers are rejected.
- Synchronization falls back to an in-place sync after a Windows sharing violation.
- Projected skill contracts stay provider-neutral.

## [0.3.2] - 2026-10-13

### Added

- `gal finalize-check` now reports a bounded-index hygiene finding as an advisory row. A new non-blocking `Advisory` check state keeps these findings from failing the receipt.
- `gal render` now warns on stderr when the project index exceeds its size budget instead of failing. The remaining size error names `project.md`.
- State merge resolution now handles `state.md` together with other unmerged paths. It reports every unresolved place in `state.md` with its line range.
- Curated publication to the public repository now runs as a guarded atomic transaction.

### Changed

- The release source of truth and controller now live in a private GitHub repository. The controller publishes a curated orphan snapshot and the release tag to the public repository, and GitLab is a backup only. See the release ADR for the topology.
- Finalization records the last-good marker as a local ref, and `gal restore` reads recovery state from that local ref. Default push, fetch, and sync do not transfer it.
- The refining-plan contract now describes the engineering review process and verdict handling more precisely.
- Workflow, projection, and sync documentation describes bounded-index hygiene handling and the local recovery ref, with updates in all language variants.

### Fixed

- Executable path checks now accept same-file Windows short-name (8.3) aliases while still rejecting case-only aliases for 8.3-rooted paths.
- Several tests that failed on hosted Linux runners and on Windows process-tree fixtures now pass, so ordinary CI no longer defers them.

## [0.3.1] - 2026-10-09

### Added

- Standalone `architect`, `analyst`, `designer`, and `releaser` commands now support isolated consultation and in-context discussion through an optional first argument `discuss`.
- Finalization can dispatch its plan-level review to the configured AUDITOR executor in a fresh context. The dispatcher validates the review receipt and writes the result to the execution prompt.
- Generated `AGENTS.md` files now include a repository command index with pointers to the tracked command templates.

### Changed

- Normal `/gal pipeline` completion now continues into finalization when the same invocation produces and verifies a `goal-verified` handback receipt with `voluntary_response_authorized: true`. Outstanding owner acceptance still stops finalization. `terminal-reverify` refreshes verification only and does not start finalization.
- Finalization permits an in-process review only when the AUDITOR route is absent and records `Review Independence: DEGRADED_SAME_RUNTIME`. Invalid or incomplete routing blocks the review instead of falling back.
- Planning-group routing settings for direct architect, analyst, designer, and releaser calls affect Codex native-agent projection only. Direct-call output now states this scope.
- **Security:** GAL's Codex executor now uses `--dangerously-bypass-approvals-and-sandbox` for dispatched child processes instead of `workspace-write`. This avoids the observed Windows sandbox setup failure and runs those children without Codex sandbox or approval enforcement.
- Workflow, configuration, projection, and setup documentation now describe the consultation commands and automatic finalization, with corresponding Japanese and Traditional Chinese updates.

### Fixed

- Executor smoke checks now accept `SMOKE_PASS` with or without the required audit receipt heading, while still checking the captured path, file bytes, and SHA-256 digest.
- Homebrew installation smoke checks now require `AGENTS.md` and verify that `gal init` does not generate the retired `CLAUDE.md` adapter.
- Dispatch tests now give the readiness probe more time to start. The Windows executor smoke test that changes `PATH` now takes the shared environment lock.

### Removed

- **Migration:** `/gal discuss <role>` and the Codex `$discuss-<role>` skills are retired. Use the standalone role command with `discuss`, such as `/architect discuss` or `$architect discuss`. `gal refresh` removes recorded GAL-owned legacy discussion skills while preserving unrecorded user directories.

## [0.3.0] - 2026-10-07

### Added

- Source worktrees now build and reuse private, immutable GAL executables under `target/gal-pipeline/`. Guarded commands run through the worktree's executable without replacing the shared installation.
- Trusted gate receipts now identify the executable and execution binding. Receipt consumers verify the executable hash and binding before accepting evidence.
- Repository writing checks now support English, Taiwan Traditional Chinese, and Japanese profiles through a pinned textlint toolchain. Checks protect code and literal tokens, validate project terminology, and produce isolated reports through CLI or MCP transport.

### Changed

- **BREAKING:** `AGENTS.md` is now the sole generated repository adapter root. `gal render-adapters` removes retired `CLAUDE.md` files only when they carry GAL ownership markers and preserves user-owned files.
- **Migration:** Runtime plugin registration now determines which fallback files GAL projects. The retired `pluginMode` settings are ignored and reported by `gal doctor`. Missing or uncertain registration keeps fallback files available.
- Source acceptance with `gal refresh` now requires both `--root` and `--source`. Invalid or shared installation roots are rejected before writes. Package managers retain ownership of shared installations and projections.
- Planning tasks now describe deliverable behavior. Human-only checks belong in `Owner Acceptance`, and owner-supplied environment requirements belong in `Preconditions`. `/plan-to-prompt` preserves both sections in the execution prompt.
- Repository adapters and dispatched task specifications now carry shared writing guidance for factual evidence, meaning preservation, and prose review. Optional checkers supplement that review.
- Agent contracts now require continued work on authorized steps until completion or a required stop, with progress updates that identify the next action.

### Fixed

- Guarded commands started from a repository subdirectory now use the repository root's executable binding. Windows private builds use paths Cargo can accept.
- Pipeline preflight, handback, and finalization receipt checks now reject missing, stale, malformed, or mismatched execution bindings. Legacy boundary and convergence checks remain available without a coordinator.
- Planning checks now reject unresolved placeholders inside commands and stop on task parser errors rather than accepting incomplete task evidence.
- Projection refreshes now use one plugin registration snapshot across skills and commands, recompute plugin ownership on each refresh, and preserve user-owned collisions. `gal doctor` uses the same registration evidence and reports uncertainty.
- Writing checks now preserve prose around protected literals and table cells, reject malformed locale arguments, retain partial repair evidence, and isolate concurrent terminology snapshot generation.

## [0.2.4] - 2026-09-30

### Added

- `$gal-pipeline` now coordinates guarded entry, implementation, testing, auditing, and convergence. It records task-scoped evidence and pauses for the required goal-backward judgment.
- Codex projections now install a hook that grants guarded pipeline entry only after a verified host checkpoint. `gal doctor` reports whether the projected hook is ready.
- Dispatch records now capture provider session and process identity evidence. Pipeline recovery can resume compatible attempts without treating incomplete or mismatched evidence as successful work.

### Changed

- Pipeline continuation now uses typed actions, bound receipts, retry ceilings, and a durable coordinator. Projection updates recover atomically across their managed output surfaces.
- Codex, Claude, Copilot, and Antigravity projections preserve the shared pipeline contract while rendering Codex-specific hook configuration only for Codex.

### Fixed

- Guarded pipeline checks now reject placeholder provider sessions, unbound evidence-only writebacks, stale grants, contradictory logs, and ordinary no-writeback attempts.
- `gal doctor` now reports actionable plugin-mode drift and static Codex hook configuration issues.
- Executor diagnostics and writeback checks now bind readiness, launch, receipt, and provider-session evidence to the same dispatch attempt.

## [0.2.3] - 2026-09-23

### Added

- Pipeline plans are checked against a task-quality checklist before dispatch. Each task now follows implementation, reconciliation, commit, testing, and audit stages.
- Documentation checks now validate Markdown links and their heading fragments across tracked files.
- Translation freshness checks now compare identifier coverage in both directions between canonical documents and translations.

### Changed

- Pipeline receipts, logs, and replay evidence are organized by plan and task. Finalization removes the plan's temporary evidence after deleting its plan files.
- The core plugin no longer bundles `github-mcp-server`, `microsoftdocs/mcp`, `microsoft/markitdown`, `DeusData/codebase-memory-mcp`, or `upstash/context7`. Users can register MCP servers in `~/.gal/local/mcp.json` or configure them in the host agent. Skills that list `context7` as optional fall back to `fetch`.
- Documentation now organizes workflow and setup guidance by function, with refreshed Japanese and Traditional Chinese translations.

### Removed

- The legacy test-first scaffold phase and its retired pipeline commands have been removed. Plans now specify task quality criteria, and independent testing and auditing evaluate each task's committed changes.

## [0.2.2] - 2026-09-11

### Added

- `gal import-plan` (`/gal import-plan`): converts a completed external plan
  into a pipeline-ready execution prompt, so plans drafted outside GAL's own
  planning flow can enter `$gal-pipeline` without being redrafted from
  scratch.
- `executorRouting.combinations`: a named registry of executor
  `model`/`effort`/`timeoutSecs` combinations. Routing entries can reference
  a combination by name instead of repeating the same executor settings.
- `gal pipeline-preflight` now prints the resolved route line before its
  summary, showing which executor and combination (or literal override) a
  run will use.

### Fixed

- A race during self-bootstrap rebuild and install, reachable when two
  pipeline runs started concurrently, is now closed by an advisory lease
  around the install step.
- `CALL_FAILED` narration now quotes the executor's raw output instead of
  paraphrasing it, closing a blind spot where the actual failure cause was
  silently dropped.
- The boundary check's affected-files lookup now requires an exact path
  match before falling back to substring matching, fixing a false positive
  when one tracked file's path was a substring of another's.
- The tester golem's `spec` mode now verifies its target and receipt before
  confirming, closing a gap where a wrong target could pass unnoticed.
- `gal release`'s Homebrew step now audits the generated formula before
  pushing it to the tap, and no longer writes a redundant version stanza
  into the formula.
- WinGet manifests now include the Golem and Golem Agents Legion package
  entries.

## [0.2.1] - 2026-09-08

### Added

- `gal render-adapters`: regenerate repo-local adapters on an
  already-initialized repo without touching `.dev/project.md` or
  `.dev/state.md`.
- Plugin-mode support: GAL can now defer skill/command distribution to a
  runtime's own plugin mechanism (Claude, Codex, Copilot, Antigravity)
  instead of writing its own copies, with a new `gal doctor` check that
  flags mismatches.
- Codex and GitHub Copilot both gained a proper plugin manifest, so `gal
  refresh` sets them up the same way it already does for Claude.
- `/gal finalize` now runs its review in-process instead of dispatching a
  separate whole-branch audit.

### Changed

- **BREAKING:** `gal init` refuses to run on a repo that's already
  initialized — use `gal render-adapters` instead. The `--force` flag is
  removed; to reset a repo, delete `.dev/project.md` and `.dev/state.md`
  yourself, then run `gal init`.

### Fixed

- `agy` dispatches no longer time out five minutes into a run.
- The version stamp GAL renders is now reproducible across machines.
- `/gal init` routes correctly again after a command-doc typo.

## [0.2.0] - 2026-09-02

### Added

- Tasks marked `Test-first: required` now follow a locked lifecycle: a
  behavior-free scaffold, a locked probe proven red, an implementation
  against that frozen probe, a rerun proving green, and only then an
  audited commit — with dedicated `gal test-first-probe` tooling to run
  and encode those probes.
- `gal pipeline-preflight --terminal-reverify` adds a closed
  re-verification mode so `/gal finalize` can no longer proceed on a
  prompt that only looks finished.
- `agy` (Antigravity CLI) dispatches now honor `--model` and `--effort`.

### Changed

- Dispatched task specs now carry an explicit worker-boundary block, and
  the `codex`/`claude` adapters suppress repository instruction
  injection, so a dispatched worker can no longer read
  orchestrator-only instructions; review independence is now framed as
  dispatch isolation rather than a required vendor/model difference.
- Dispatched `test`/`audit` results now flow through a phase receipt
  that the `gal` binary validates and applies, instead of the executor
  editing the execution prompt directly.
- A task marked `Test-first: not-applicable` now satisfies the
  `implement` phase with either a completed or a no-writeback attempt.
- Snapshot handling and cleanup around test-first tasks are now
  transactional and crash-safe, and goal verification is now bound to
  a terminal-receipt hash.

### Fixed

- `NoWriteback` detection is now content-aware (a SHA-256 over the
  actual bytes, not just git status flags), and no longer misfires as
  `WorkdirEscape` from ordinary activity in sibling worktrees.
- `gal finalize-check` no longer mutates the repository; its
  sync-idempotency row is now read-only.
- A dispatched `implement` that exits 0 without writing anything is now
  caught as a `no-writeback` state instead of counted as completed.
- `/gal finalize`'s branch-audit now recognizes a same-runtime dispatch
  failure and runs a compensating review instead of treating it as a
  successful independent audit.
- Test-first probe parsing no longer breaks on a backtick-wrapped
  `Expected failures:` header or a nested code fence.
- Test-first contracts no longer reject a task whose production and
  test code live in the same file.
- `agy` dispatches now always pass `--add-dir <workdir>`; without it,
  `agy` wrote into its own scratch directory and missed the
  workspace's `AGENTS.md`/`GEMINI.md` instructions while still
  reporting success.
- Home-directory resolution for `~/.gal/config/config.json` is now
  handled by one shared function instead of three diverging copies.
- Machine-local "personal" settings can no longer leak into shared
  adapter output or match a repository they shouldn't apply to.

## [0.1.4] - 2026-08-24

### Added

- `gal doctor` gained an OpenCode projection health check that detects drift
  between the source pipeline skill and the copy projected into OpenCode.
- Pipeline fix-mode rounds are now validated before they run: a fix attempt
  that changes no file is rejected instead of being retried silently.
- `gal pipeline-handback-check` is wired into the CLI to enforce progressive
  handback authority, so repeated handbacks on the same task are capped
  instead of allowed to loop indefinitely.
- OpenCode agent files are now written and pruned individually instead of
  swapping the whole managed-artifact directory, so a partial write can no
  longer wipe agent files that were not part of the change.

### Changed

- Removed the retired Gemini runtime and every reference to it across the
  CLI, docs, and translated manuals — GAL no longer supports Gemini as a
  runtime.
- Removed the unreachable per-host MCP config writer, and removed MCP
  configuration from the releaser role's documented source list — MCP setup
  is no longer part of the releaser contract.
- Pipeline receipts are handled more strictly: partial reads, stale
  receipts, and unconfirmed leases are now rejected instead of accepted, and
  receipts are scoped per plan instead of shared globally.

### Fixed

- Fixed several OpenCode integration and projection issues surfaced by
  `gal doctor`, including stale legacy paths and an incorrect remediation
  message for a missing Claude skill surface.
- Fixed the `boundary-check` gate incorrectly flagging workflow-state files
  that belong to the plan currently running through the pipeline.
- Fixed the pipeline handback classifier letting resolved handback blocks
  and a pending stop-at mask genuine `human-required` and `retry-ceiling`
  states.
- Fixed a workspace compile break introduced by a new `CommandKind` variant.
- Fixed dispatch and `gal doctor` tests that could read the real user home
  directory instead of an isolated test path.

## [0.1.3] - 2026-07-31

### Added

- `gal release-notes` drafts a CHANGELOG section from a commit range.
- `gal release` requires a curated CHANGELOG section for stable versions.

### Changed

- `/gal finalize` resolves a `.dev/state.md`-only merge conflict automatically.

## [0.1.2] - 2026-07-29

### Added

- `gal planning-check` gained an `approval-shape` row. A plan's `## Approval`
  section must now carry exactly four lines in the fixed order `Human approval`,
  `Architect review`, `Design review`, `Business review`, each written as
  `- <label>: [<token>]` with an optional ` — <reason>` tail, and each token
  drawn from that field's closed vocabulary. Failures name the offending field,
  the expected order, and the closed set, so the message is actionable without
  reading the checker source.
- `gal planning-check` gained a separate `arch-review-consistency` row. It is a
  biconditional: `Architect review: [clear]` holds if and only if a standalone
  `<!-- ARCH_REVIEW: CLEAR -->` marker exists in the plan. The pre-existing
  `arch-review-clear` row only inspects the marker, so it could not see the
  token and the marker drifting apart. This row catches that in both directions.

### Changed

- **Breaking for existing plans.** Both plan templates now ship the four-line
  Approval block. The retired `Additional domain review` line and the spaced
  `[not requested]` spelling no longer validate. Plans written against the old
  three-line shape fail `approval-shape` with a prescriptive migration message.
- `/plan-to-prompt` now gates on the literal line `- Human approval: [approved]`.
  The previous contract accepted `[clear]` and instructed the reader to treat
  equivalent explicit approvals as satisfied. Both readings are removed, so the
  gate no longer depends on model interpretation.
- `/deep-planning` review lanes now write deterministic Approval tokens. The
  architect lane maps approve and block to `[clear]` and `[blocked]`. The design
  and business lanes each name their own write-back targets and map approve,
  block, and untriggered to `[clear]`, `[blocked]`, and `[not-requested]`.
- The operator manual and its Japanese and Traditional Chinese translations now
  quote the exact approval literal and list all four fields with their closed
  vocabularies, replacing the old equals-sign prose.

### Fixed

- `gal finalize-check`'s `durable-layer-commit` row no longer scrapes a hash out
  of the plan's task lines. It is registered in `--hygiene-only` mode and
  verifies exactly the hash the orchestrator supplies through `--durable-commit`.
  An omitted flag reports `NotRun` so the receipt fails closed instead of passing
  vacuously on whatever hash happened to be nearby.
- `gal planning-check` no longer treats a by-design deleted English draft as a
  checker failure. Once `/plan-to-prompt` stamps a real 64-lowercase-hex
  `prompt-hash` together with `equivalence-verdict: EQUIVALENT`, the draft's role
  has ended and its absence is expected, so `localized-metadata` and
  `machine-anchor-parity` pass. Every other combination — pre-prompt
  placeholders, a malformed hash, a mixed hash and verdict pair — keeps a missing
  draft a hard failure. The terminal-state check runs before the self-referential
  `rendered-source-hash` comparison, which previously stranded such plans in a
  permanently failing state with no way to re-stamp them.

## [0.1.1] - 2026-07-22

### Fixed

- The naming gate's full-tree and staged scans are now git-proven and fail
  closed. A scan that cannot establish its file set from git reports failure
  instead of silently passing on an empty set.

## [0.1.0] - 2026-07-13

First public release. The `gal` binary ships the control-plane command surface,
the golem agent roster, the receipt-driven planning and pipeline gates, and
repo-local adapter generation for Claude Code, GitHub Copilot, Gemini, Codex,
and Antigravity CLI.

[0.1.3]: https://github.com/monkey1wizard/Golem-Agents-Legion/releases/tag/v0.1.3
[0.1.2]: https://github.com/monkey1wizard/Golem-Agents-Legion/releases/tag/v0.1.2
[0.1.1]: https://github.com/monkey1wizard/Golem-Agents-Legion/releases/tag/v0.1.1
[0.1.0]: https://github.com/monkey1wizard/Golem-Agents-Legion/releases/tag/v0.1.0
