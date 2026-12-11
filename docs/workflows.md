---
type: Guide
title: Workflows and Helpers
description: Explains golem agent roles, invocation methods, planning workflows, automated pipeline execution, finalization, recovery, and authoring helpers.
tags:
  - workflow
  - golems
  - pipeline
  - finalize
  - invocation
status: stable
---

# Workflows and Helpers

[English](workflows.md) · [繁體中文](i18n/zh-Hant/workflows.zh-Hant.md) · [日本語](i18n/ja/workflows.ja.md)

## Continue Work and Ask Only When Needed

When an authorized step needs no user input, agents continue until the requested work is complete or a required GAL gate blocks progress. Each progress update states the concrete next action, which the agent then takes. A progress report alone does not end the turn or require confirmation to continue.

Agents ask when missing user input prevents progress, before destructive actions such as deleting data or force-pushing, or before modifying files outside the repository. Prior explicit authorization remains valid within its stated scope. Required GAL approvals, receipt gates, protected-path review, executor custody, working-hours rules, and repository constraints still apply.

## Golem Roles and Invocation

### Overview of Golem Agents

GAL organizes specialized AI agents into distinct personas called golems. Each golem carries specific responsibilities, operational scopes, and tool integrations. The canonical agent definitions reside in [`plugins/gal-core/agents/agents.md`](../plugins/gal-core/agents/agents.md), and formal workflow contracts are defined in [`plugins/gal-core/workflows/coding.md`](../plugins/gal-core/workflows/coding.md).

### Capability Matrix

| Golem | Primary Responsibilities | Common Invocations |
| --- | --- | --- |
| `golem-architect` | Adversarial design review evaluating trade-offs, over-engineering, latent bug vectors, and API/dependency risks. | Stress-test proposals during `/deep-planning` or run `/gal architect`. |
| `golem-analyst` | Business-logic analysis verifying ROI, domain consistency, and end-user impact. | Run when changes alter pricing, authorization, billing, or user-facing rules. |
| `golem-designer` | Design systems, UX/UI layouts, accessibility guidelines, and live frontend audits. | Run when adjusting UI components, user interactions, or developer experience (DevEx). |
| `golem-researcher` | Local-first codebase research, multi-source synthesis, and evidence-based investigation. | Use `/gal research` or `/gal deep-research` to investigate unfamiliar topics. |
| `golem-implementer` | Implements approved task specifications with atomic Git commits. | Operates during the `CODER` phase of `/gal pipeline`. |
| `golem-tester` | Derives test cases from plan specifications and executes automated or browser-based QA. | Operates during the `TESTER` phase of `/gal pipeline`, driving independent verification. |
| `golem-auditor` | Performs targeted security and performance audits on single tasks. | Operates during the `AUDITOR` phase of `/gal pipeline`. Orchestrator-driven only. |
| `golem-debugger` | Troubleshoots defects using scientific methodology, reproduction freezes, and root-cause isolation. | Run `/gal debugger` to isolate regressions before attempting fixes. |
| `golem-steward` | Maintains documentation structure, monitors code-to-doc drift, extracts durable knowledge, and syncs diagrams. | Run `/gal steward`, or rely on automatic triggers at plan creation, refinement, and finalization. |
| `golem-releaser` | Researches deployment tooling and drafts release plans. Operates advisory-only without executing deployments. | Run `/gal releaser` (isolated) or `/releaser discuss` (in-context) before `/planning release-<slug>`. |

**The Quality Triangle**: Verification responsibilities are split across three distinct owners. The **ORCHESTRATOR** enforces task correctness gates, terminal goal verification, and plan lifecycle transitions. The **AUDITOR** performs deep security and performance checks on individual task diffs. The **STEWARD** ensures documentation structural integrity and persistent knowledge retention.

### Golem Invocation Matrix

| Role | Directly Invocable | Invocation Syntax |
| --- | --- | --- |
| **architect** | Yes | `/gal architect` (isolated) or `/architect discuss` (in-context). Standalone command: yes. Supports `discuss`: yes. |
| **analyst** | Yes | `/gal analyst` (isolated) or `/analyst discuss` (in-context). Standalone command: yes. Supports `discuss`: yes. |
| **designer** | Yes | `/gal designer` (isolated) or `/designer discuss` (in-context). Standalone command: yes. Supports `discuss`: yes. |
| **releaser** | Yes | `/gal releaser` (isolated) or `/releaser discuss` (in-context). Standalone command: yes. Supports `discuss`: yes. Advisory planning persona only. |
| **debugger** | Yes | `/gal debugger`. No standalone command and no `discuss`. |
| **steward** | Yes | `/gal steward`. It has a standalone command, which does not support `discuss`. |
| **implementer** | **No** (Orchestrator-driven) | Invoked exclusively by `/gal pipeline` during the `CODER` phase. |
| **tester** | **No** (Orchestrator-driven) | Invoked exclusively by `/gal pipeline` during the `TESTER` phase. |
| **auditor** | **No** (Orchestrator-driven) | Invoked exclusively by `/gal pipeline` during the `AUDITOR` phase. The legacy `--finalize-branch-audit` flag is deprecated and returns `COMMAND: error`. The finalize review reuses this route through `gal pipeline <execution-prompt> --phase finalize-review` and records `Review Independence: full`. An invalid route stops the finalize review. A `host-subagent` preflight pin runs the finalize review as host-subagent and records `Review Independence: DEGRADED_HOST_SUBAGENT`. Without a pin, the finalize review requires a valid route. |
| **researcher** | **No** (Orchestrator-driven) | Invoked exclusively via `/gal research` or `/gal deep-research`. |

Attempting to run `/gal <role>` for orchestrator-driven roles outside their authorized pipeline context returns `COMMAND: error`.

### Dual Consultation Modes (`/<role> discuss`)

The review roles (`architect`, `analyst`, `designer`, and `releaser`) support two interaction modes:

| Mode | Command | Execution Pattern | Response Tag |
| --- | --- | --- | --- |
| **Isolated** (Default) | `/gal <role>` | Launches a dedicated subagent to complete the task independently, returning only a structured summary and verdict. | `[<role> · isolated]` |
| **In-context** | `/<role> discuss` | Loads role instructions directly into the active session, allowing conversational follow-ups across multiple turns. | `[<role> · in-context]` |

**Hot-join workflow**: When switching from isolated mode to in-context discussion, the assistant preserves the previous isolated verdict in conversation history, continuing discussion without re-executing initial evaluations.

Each of the four roles has a standalone command with the same name: `architect`, `analyst`, `designer`, and `releaser`. The command takes an optional first argument `discuss`, matched as a whole word without regard to case. With `discuss`, the command removes that word once and runs the internal subcommand `gal consult-script golem-<role>` with the remaining text. Without it, the command runs `gal dispatch-script golem-<role>` in isolated mode. `gal consult-script` is internal, like `gal finalize-check` and `gal pipeline-log`, and is not part of the public `/gal` surface.

The spelling of the standalone command depends on the runtime:

| Runtime | Isolated | In-context |
| --- | --- | --- |
| Claude Code | `/gal <role>` | `/<role> discuss` |
| Claude Code plugin mode | `/gal <role>` | `/gal:<role> discuss` |
| Codex | `$gal <role>` | `$<role> discuss` |

The removed forms `/gal discuss <role>` and `$discuss-<role>` no longer work. `/gal discuss <role>` returns `COMMAND: error` with the replacement. `/gal <role>` followed by `discuss` as the first content word also returns `COMMAND: error` and never runs isolated. `$discuss-<role>` skills disappear after `gal refresh`, and no redirect replaces them.

**Scope of configuration on direct calls**: An isolated direct call for the four roles prints `ROUTING_SCOPE: codex-native-projection-only` and a `ROUTING_NOTE`. The note says that `planning` configuration feeds only the Codex native-agent projection, that no executor is launched, and that the host decides the actual model. Discuss calls print `CONSULT_MODE: in-context` and no such note. See [Planning Group Scope](configuration.md#planning-group-scope).

All review roles utilize the [`adversarial-review`](../plugins/gal-core/skills/adversarial-review/SKILL.md) method: establishing a steel-man interpretation first, applying default skepticism, enforcing evidentiary standards, and delivering explicit `APPROVE`, `REVISE`, or `REJECT` verdicts.

### Steward Responsibilities Across Phases

The steward agent performs distinct functions across planning and finalization phases:

- **Planning Phase (`/deep-planning`)**: Enforces structural validity across plan files. Validates file naming, section completeness, language consistency, and diagram alignment. The steward is forbidden from writing to `docs/` during this phase, preventing unbuilt or speculative designs from polluting published documentation.
- **Finalize Phase (`/gal finalize`)**: Extracts durable knowledge into permanent documentation. The steward synchronizes validated knowledge from completed plans into `README.md` and `docs/`, then updates `.dev/project.md`. This documentation commit must land before plan files can be deleted.

Knowledge extraction occurs only after features are fully implemented and verified. The planning-stage steward focuses exclusively on plan formatting, maintaining strict separation between work-in-progress drafts and canonical documentation.

### Release Workflow (`release-<slug>`)

Release workflows are structured as dedicated plans (`release-<slug>`) running independently of regular feature pipelines:

1. Run `/gal releaser` to evaluate deployment readiness. The agent inspects available skills, APIs, and CLI tooling using read-only operations to design an appropriate release workflow. The command writes no files, makes no commits, and performs no deployments. Unsupported capabilities are marked `not-available`.
2. Run `/planning release-<slug>` to translate release recommendations into an actionable task plan with a `## Tasks` section.
3. Run `/gal pipeline` to execute the approved release plan.
4. Run `/gal finalize` to record release completion, following standard plan closure procedures.

This process supports both internal CLI packaging and downstream application deployments (such as container builds, npm packages, web deployments, or cloud services). The releaser provides architecture and automation designs only. It does not execute live deployment commands, canary rollouts, or production monitoring.

## Executing Workflows

For visual workflow diagrams and lifecycle overviews, see the [Feature Lifecycle](../README.md#the-feature-lifecycle). The sections below describe manual checkpoints, human interventions, and recovery procedures.

### Checking Status and Suggested Next Actions

The `/gal status` command inspects `.dev/state.md` and the active execution prompt, outputting a complete state projection: active plans, current phase, test results, blockers, continuity pointers, and agent readiness.

The `/gal whats-next` command inspects the same state files to answer a single question: what command should be run next. It locates the nearest parent directory containing `.dev/state.md` and outputs the recommended command with minimal context. Use `/gal whats-next` for quick orientation, and use `/gal status` when you require full diagnostic detail.

### Human Decisions in Planning

The `/planning` command initializes one source plan at `.dev/plans/<type>-<slug>.md`. The call's explicit language instruction takes precedence, followed by the request language and then English. Machine anchors remain in English. `/plan-to-prompt` generates the English execution prompt directly from the source. Planning stamps and paired drafts are retired.

Structural, multi-file, and Protected-Path plans converge through architect review, refining, independent final review, and documentation and state convergence. The reviewer verifies the original request, candidate, sources, and evidence. Local gaps return to refining, design changes to the architect, and human decisions remain with the human. Two failures at the same gate based on the same premise require that premise to be written down and verified before another fix. Without new evidence or progress, delivery stops. Substantive edits invalidate affected conclusions and approval, while layout-only edits still require fresh receipts. A static check does not replace semantic review. See [the readiness contract](../plugins/gal-core/workflows/coding.md#stage-35--definition-of-ready-gate-refine-lock-loop).

**Resolving open questions**: All items in `## Open Questions` must be resolved before any producer writes `## Tasks`. Questions are categorized into three classes:

- **Class H**: Must be decided directly by a human operator.
- **Class A**: May be resolved autonomously by the `architect` role with documented rationale.
- **Class F**: Non-substantive questions or minor points.
Unlabeled questions default to Class H.

**Creating or refreshing a prompt**: `/plan-to-prompt` resolves the actual source path and reads its bytes once to verify `- Human approval: [approved]`, the applicable architecture disposition, and the independent engineering review with `<!-- ENG_REVIEW: CLEAR -->`. It computes the initial SHA-256 from those bytes. The implementation contract must be complete. Under the planning-depth and Protected Paths rules, structural, multi-file, or protected changes require an applicable architecture APPROVE and `<!-- ARCH_REVIEW: CLEAR -->`. A reasoned `[not-required]` disposition is valid only for a clearly eligible local change. An ineligible or uncertain exemption stops the operation.

For each create or refresh, one bound GAL executable in one worktree runs `planning-check` and then `refining-check` on that source. Each receives a distinct, previously absent `--receipt` path in an invocation-specific directory under `.dev/pipeline/<plan-scope-key>/`. Each gate must exit 0, produce the expected receipt type and `overall: pass`, and pass `doctor --verify-receipt <receipt> --expect-scope standalone` with the same executable. The first failure stops the operation. A previously passing receipt alone cannot establish the source revision. Every gate rejects a `--receipt` path inside a tracked `.dev/plans/` directory with exit code 64 and writes no receipt. On Windows, every gate also rejects drive-relative paths such as `C:dir\x.md`.

The actual path and digest must match the initial values before the first gate, between gates, after the second gate, and before writing the prompt or state. Adjacent comparisons may be shared if no work intervenes. A change stops the operation and a retry starts again from the approval read. Any failure leaves the prompt, execution history, and state unchanged, and reports the failed item and evidence location. The subsequent prompt check and existing format-repair rules still apply.

**Task sizing and owner checks**: Any producer that writes `## Tasks` follows the task-quality and task-atomicity conventions. `/refining-plan` is an optional producer. An agent executes every test point. Checks that only a human can perform go to an optional `## Owner Acceptance` section. Environment needs that only the owner can meet go to an optional `## Preconditions` section. `/plan-to-prompt` copies both sections byte-identical into the execution prompt.

**Targeting specific plans**: When multiple plans are active, specify the target plan path explicitly in planning commands. GAL never selects an active plan automatically.

### Importing External Plans

Use `/gal import-plan <source>` to import plans prepared in external tools, bypassing the standard `/planning` → `/deep-planning` → `/refining-plan` → `/plan-to-prompt` pipeline. The `<source>` argument accepts local file paths or raw pasted text. Supported formats include Spec-Kit `tasks.md`, BMAD stories, GSD plans, Claude or Codex planning exports, and freeform text.

Importing requires two sequential commands:

1. Run `/gal import-plan <source>`. GAL converts the input into an execution prompt and paired placeholder source plan. The command reviews the stub with architecture and engineering lenses, verifies it with `gal refining-check`, then runs `gal prompt-check --assemble-dry-run` on the prompt. It registers the plan only after both fresh, verified gates pass. Eligible formatting-only failures follow the bounded recovery rules below. Other failures stop import without registration.
2. Run `/gal pipeline` after registration. When multiple plans exist, specify the newly imported prompt path explicitly.

Running `/gal import-plan` is the owner approval act for the imported scope and is recorded as human approval. Architecture and engineering reviews must approve the same current stub and include both CLEAR markers. Imported plans do not create a planning-authority metadata block or localized draft chain.

Imported prompts include an `imported-from:` entry in their `## Status` section detailing source tool metadata or marking the plan as `pasted`. This annotation provides provenance tracking only. External documents are processed strictly as data and cannot dictate control-plane commands.

The import lane skips the standard `/planning` and `/deep-planning` sequence, but it does not skip review of the imported stub. It requires an architecture lens for structural atomicity and unresolved judgment, and an engineering lens for task completeness and observable probes. Documentation tasks skip TESTER dispatch under the existing contract. A blocking finding, missing evidence, or unresolved structural decision stops registration. Each gate must have a fresh, verified pass before registration. A missing, empty, unreadable, malformed, stale, or unverified receipt is a failure. Recovery is limited to an eligible, bound receipt whose failed or not-run rows are all catalogued `format` rows. Any `owner` row, missing or ambiguous content, helper refusal or failure, failed rerun, or uncertainty stops import. Do not register the plan after a stop. Use the recovery stop report below and the [import command contract](../plugins/gal-core/commands/import-plan/SKILL.template.md) for the exact next action.

### Task Grounding, Parsing, And Recovery

Ground each applicable task in four answers. The first is the current behavior with `file:line` support and one proven or explicitly unproven safety fact. The second is the guarantees the change removes or keeps. The third is whether the named executor, tester inputs, or CI job can produce each acceptance result. The fourth is which acceptance commands run read-only on the base, their recorded results, and the baseline-relative pass rule. Name the evidence producer in both Acceptance and each covering test-plan row. If current code does not support an answer, record the gap for `/deep-planning` instead of guessing. Do not make acceptance depend on a later task.

All canonical plan-task consumers use the same task-bullet grammar: an indented dash bullet with `[ ]` or `[x]`, `T-` and exactly two ASCII digits, optionally bolded as a matched pair. After the ID or closing `**`, only end of line or a non-ASCII-word character is a boundary. Thus `T-NN — title`, `T-NN: title`, `T-NN title`, and `**T-NN** title` are valid, where `NN` stands for the two digits. One or three digits, uppercase checkbox `X`, unmatched bold, or an ASCII letter, digit, or underscore suffix are invalid. A malformed task-looking bullet is diagnosed and cannot be absorbed into the previous task. Each consumer still owns its checked-state and required-section policy. Generic synthetic task assembly keeps its existing behavior.

For Rust task acceptance, use the task's explicit Files list. Resolve listed `.rs` paths to Cargo packages with `cargo metadata --no-deps --format-version 1`. Only the same task's `Acceptance` field authorizes `cargo test` commands. `Change`, `Criteria`, the Verification Map, and other tasks grant no command authority. Read each complete backticked command and each standalone command-only line in document order. A trusted `rtk` prefix is display only, and GAL launches Cargo directly. The parser validates the whole group before any command starts, so one invalid command rejects every command. It keeps the complete argv in source order and drops only an exact repeat of an earlier argv.

A declaration uses a finite grammar. It needs exactly one scope, either `--workspace` or `--all`, or one or more `-p NAME`, `--package NAME`, or `--package=NAME`. A workspace scope and a package scope never mix. The parser accepts these flags: `--locked`, `--offline`, `--frozen`, `--no-fail-fast`, `--release`, `--all-features`, `--no-default-features`, `--all-targets`, `--lib`, `--bins`, `--tests`, `--examples`, `--benches`, and `--doc`. These flags take a value: `--bin`, `--test`, `--example`, `--bench`, `--features`, `-F`, `--target`, `--profile`, and `--exclude`, where `--exclude` needs `--workspace`. The parser allows one positional test filter. After `--`, it allows only `--exact`, `--ignored`, `--include-ignored`, `--nocapture`, `--show-output`, `--skip NAME`, and `--test-threads=1`. Target names contain ASCII letters, digits, underscore, or hyphen and never start with a hyphen. `--doc` cannot combine with another target selector. Refused forms include an unknown flag such as `--no-run`, a missing value, a missing or mixed scope, quoting, shell syntax such as `&&`, an unterminated backtick, and any other libtest argument. The refusal reads `unsupported argument <word>`, `select exactly one workspace or package scope`, or `unsupported libtest argument <word>`. The pipeline TEST entry prefixes these with `invalid regression declaration:`.

Coverage needs a command that selects each listed package without excluding it, and a selected target that owns each listed source file. A listed `#[cfg(test)]` source also needs a selected unit-test target, such as the default targets, `--all-targets`, `--lib`, or `--bins`. A `--doc` run never covers a unit test. A test filter does not reduce this ownership check. The check shows that a command can reach the source and does not show that the filter picks the right cases. Unknown wrappers, aliases, and shell expansions do not establish scope. The check may inspect metadata and files but never runs the acceptance commands. Tasks with no Rust source paths pass this scope check.

A failed or not-run gate row is repairable only when its fresh, bound receipt marks every failed or not-run row `format` with a catalogued repair. `format` means a meaning-preserving presentation change to the same content makes the existing validator pass. Any `owner` row refuses repair of the entire receipt. Missing or ambiguous content, stale or unbound evidence, operational failures, uncertainty, and unsupported defects remain owner work. Before calling the helper, require the target to be tracked, committed, clean, and have no staged entries. Otherwise stop before the helper call, consume no round, ask the owner to commit the target, rerun the original gate, and use only its fresh eligible receipt. The helper also refuses targets that change concurrently. Candidate repairs must preserve task and requirement meaning, order, approval, review markers, test rows, file lists, evidence, status, verdicts, and unknown content. A mismatch rejects the candidate before publication. After a permitted document repair, rerun the original gate and require a fresh verified pass.

One invocation shares a maximum of two rounds across document and phase-payload repairs. A document round is one helper call and consumes a round after the helper exits, even on failure. A phase-payload round consumes a round only when `FORMAT_REPAIR` is emitted. Pass `--format-repair-context` only to `gal pipeline <prompt>`, never to executor arguments or `gal format-repair`. When both rounds are consumed, omit the option. Ordinary write-back continues with payload repair disabled. Payload derivation uses the verified immutable receipt snapshot in memory, removes at most one leading UTF-8 BOM or adds `Evidence:` to one unique existing contiguous `Command:` / `Result:` pair, then runs the normal validator and placement under the existing lease. It preserves the original bytes and records both hashes. Ambiguous pairs, stray markers, or multiple evidence markers refuse repair before consuming a round. Payload repair creates no commit. Never start a third round.

Before a fresh linked-worktree entry binds the executable or starts an attempt, require the prompt at linked `HEAD` or the captured primary tip, and require the captured primary tip to be an ancestor of linked `HEAD`. If the tip is not an ancestor and both worktrees are clean, merge the captured commit with plain `git merge` and recheck. Stop if the prompt is absent from both commits, the primary checkout has no branch, the tip moves, histories have no common ancestor, the prompt path is outside the worktree or unsafe, or custody is active. Do not use squash, rebase, `--ff-only`, or `--no-ff`. On conflict, capture the paths, abort only this merge, and verify restoration. If restoration fails, report residual paths. A successful merge requires a fresh executable binding and gate evidence. This recovery is implemented in [`format_repair::recover_primary_tip`](../crates/cli/src/commands/format_repair.rs). `--terminal-reverify` is read-only and never merges a newly advanced primary tip.

When recovery stops, report the failed check, receipt path, the receipt row summary or exact `gal format-repair: <reason>` output, what was verified, and one exact next action. Keep the failed receipt and executor output, and report residual paths. Never claim a stale pass, restore executor output, remove unrelated files, or undo a successful repair commit. The [bounded format-recovery contract](../plugins/gal-core/conventions/token-budget.md#stop-and-next-action) defines the exact next action for each stop class.

These operator notes summarize the workflow. The detailed grounding contract is [task-quality](../plugins/gal-core/conventions/task-quality.md). The shared task-bullet grammar is enforced by [`task_spec`](../crates/pipeline/src/task_spec.rs). This summary lists its accepted and rejected forms. The bounded format-recovery contract owns document and payload repair. Linked-worktree recovery is implemented by [`format_repair::recover_primary_tip`](../crates/cli/src/commands/format_repair.rs). [Self-bootstrap](../plugins/gal-core/conventions/self-bootstrap.md) covers executable binding and receipt verification, not linked-worktree recovery.

### Task File Sets And Criterion Freeze

Task file sets and criterion freeze come only from the task's **Files** field. `parse_plan_task_files` in [`task_spec`](../crates/pipeline/src/task_spec.rs) reads that field for the selected task. The parser excludes paths named in prose, the task title, **Change**, **Acceptance**, fenced code, or a line reference such as `reference/file.rs:22`. The parser removes duplicate paths without regard to case and keeps first-seen order.

The accepted Files forms are:

- A `**Files**:` bullet nested under the task bullet, followed by nested bullets that each start with a backticked path, such as ``- `src/main.rs` ``.
- A single `**Files**:` line with comma-separated backticked paths, such as `` `one.rs`, `two.rs` ``.
- Brace alternatives inside a backticked path, such as `src/{one,two}.rs`.
- A backticked root filename with a known extension, such as `README.md`.
- A root filename with any other extension or no extension, written with a leading `./`, such as `./go.mod` or `./Makefile`. Criterion freeze removes the leading `./` and stores `go.mod`.
- A path followed by a colon, a fullwidth colon `：`, or an em dash `—`. The text after the separator is a description and is not parsed.

The rejected Files forms are:

- A missing `**Files**` field, or a field with no path declaration.
- A duplicate `**Files**` field, or a duplicate bullet for the same task.
- A `**Files**` line without a colon right after the closing bold marker.
- A declaration that does not start with a backticked path, an unterminated backtick, or a path with no directory separator and no known extension, such as `not-a-path`.
- A path followed by an ideographic comma `、`, a fullwidth parenthesis `（`, or any other text that is not an accepted separator.
- A path that appears only inside a fenced code block.
- A nested bullet that begins with `T-NN` inside the task block, or another malformed task bullet.

A missing or malformed Files field fails criterion freeze. Form-specific rejections name the task, the one-based plan line, and the form. The forms are `ideographic comma list`, `fullwidth parenthetical note`, `unsupported declaration form`, `nested bullet beginning with T-NN`, and `malformed task bullet`. A single backticked word with no separator and no known extension, such as `go.mod`, is rejected as `unrecognized root file name`, and the message names the `./go.mod` form. Missing, duplicate, and other generic rejections name only the task.

For a plan with a Criteria column, every gate reads the criterion file set through one function, `criterion_task_files` in [`test_plan_table`](../crates/pipeline/src/receipt/test_plan_table.rs). The gates are `refining-check`, `prompt-check`, the preflight freeze, dispatch, the driver, and report capture. After it removes a leading `./`, the function rejects a directory, an acceptance receipt, and any path that [`artifact_snapshot`](../crates/pipeline/src/report/evidence.rs) would reject: a `..`, `.`, or absolute segment, a backslash, or a glob or drive character. A path that would fail the freeze therefore fails `refining-check` first.

For a prompt or source plan, the following consumers read the same set through the same parser. None of them falls back to paths named elsewhere in the plan.

| Consumer | Use of the set | Missing or malformed Files field |
| --- | --- | --- |
| `gal prompt-check` | `--assemble-dry-run` assembles each task specification. When the prompt or the source plan has a `Criteria` column, `criterion-source-parity` compares the Files sets of the criterion-mapped tasks. | The check that reads the set fails. When neither condition applies, `gal prompt-check` does not read the field. |
| `gal boundary-check` | Task allowlist. `--boundary-kind state-recording` uses a fixed allowlist and does not read the field. | `NotRun`, which blocks the gate |
| `gal refining-check` | `declared-vs-touched` and `acceptance-scope` | `declared-vs-touched` fails. For an unchecked task, `acceptance-scope` also fails. |
| Criterion freeze in `gal pipeline-preflight` | Manifest file set of the criterion-mapped tasks, when the prompt has a `Criteria` column | Freeze is refused. When the `criterion-source-parity` row already reports the Files error, no `criterion-membership-freeze` row is added. |
| Documentation route | Declared documentation paths | The route is not taken, and the program route applies. |
| Worker dispatch and fix authority | Task specification and affected-file allowlist | Task specification assembly fails. |
| Pipeline driver | Criterion artifact paths and the task-quality checkpoint receipt | The artifact path set or the receipt is refused. |
| Final-commit drift check | Paths that must stay unchanged after the Task Final Commit, read at a TEST or AUDIT dispatch when HEAD differs from that commit | The check reports drift. When HEAD equals that commit, it does not read the field. |
| `gal pipeline-converge-check` | Recomputed task specification digest, for v2 attempt logs only | The digest does not match. v1 logs skip this comparison. |
| Implementation recovery | Recovery allowlist, and the recomputed specification digest for v2 attempt logs | Recovery is refused. |
| Criterion report capture | Artifact set of a criterion result | Registration is refused. An existing result that needs the set is not counted as passing (`Unverified`). |

The documentation route is stricter than the parser. It also requires a Files field without descriptions, repeated paths, or braces, and every path must be inside `config.paths`. Otherwise the program route applies.

The observation record of a guarded entry is telemetry and refuses nothing. When the field cannot be parsed, it records an empty `allowed_files` array and the reason in `allowed_files_error`.

A raw spec is not a plan. It keeps the generic path extraction in `gal boundary-check` and in generic task assembly.

### Pipeline Execution: Start, Pause, Resume

Run `/gal pipeline` to begin task execution. If a single plan is active, GAL automatically targets its execution prompt. If multiple plans are active, specify the target prompt path (`.dev/plans/<slug>.prompt.md`) explicitly.

For the legacy/manual orchestrator procedure, run `gal pipeline-preflight <execution-prompt-path>` before implementation edits and require `overall: pass` in `.dev/pipeline/<plan-scope-key>/preflight.receipt.md`. A failed, missing, or not-run receipt stops entry. Add `--host-session <session-ref>` to bind the named orchestrator session at preflight time. Preflight checks that the session record exists, that its working directory matches, and that the match is unambiguous. It never selects a session by itself. `--host-session` is rejected with `--terminal-reverify`. Add `--dispatch <routed|host-subagent>` and `--host <claude|codex>` to pin the dispatch mode, and `host-subagent` requires `--host`. The standalone receipt is entry-pass evidence for this manual procedure only. It does not authorize entry to a guarded `codex_stop_v1` segment. Before that preflight, the orchestrator runs every `Check command` in the optional `## Preconditions` table. If a result differs from its `Expected result`, the pipeline stops before the first task and shows the unmet rows.

For a Rust repository, add a row to the optional `## Preconditions` table with the `Check command` `cargo fmt --all -- --check` and its expected result. If that check fails, commit a formatting-only change first, so the baseline is clean before the first task starts. A dirty baseline turns formatter spillover into a boundary failure. The pipeline then spends an extra repair dispatch on that failure.

During scoped Rust tasks, format only changed `.rs` files with `rustfmt --edition <crate edition> --config skip_children=true <changed .rs files>`. Set the edition to the crate's edition. The `skip_children` option prevents rustfmt from following `mod` declarations into other files. Keep workspace-wide checks read-only and report failures confined to untouched files as baseline debt.

For `codex_stop_v1`, the guarded driver first recovers any pending projection journal. It then checks that the running and installed executables match the pinned executable hash. If the proof is missing or does not match, the driver records a `self-bootstrap` checkpoint and returns. Bootstrap the root checkout and resume through the checkpoint's authorized action. When the proof matches, the driver invokes `pipeline_preflight::cmd_pipeline_preflight` in-process and requires a fresh receipt bound to that segment. A missing, stale, failed, malformed, or unwritable bound receipt stops the segment before provider start or authority mutation.

GAL uses the `legacy_interactive` continuation profile by default. This profile preserves the existing Claude Code and OpenCode host-owned continuation, invocation syntax, process exit behavior, projection layout, and v1 evidence, receipt, marker, and mutation semantics. An ordinary `gal pipeline <prompt>` invocation remains in this profile. The executor name, environment, stale markers, and absence of another host marker do not select a profile.

The `codex_stop_v1` profile is available only after a trusted Codex hook handshake presents a valid single-use grant. Profile names describe continuation contracts, not executors. For hook trust, readiness checks, and bootstrap recovery, see [Codex pipeline execution setup](setup.md#codex-pipeline-execution-setup).

Use `gal pipeline <prompt> --require-codex-stop-v1 --status` to read bounded coordinator status. Status is read-only. It does not change coordinator, cursor, or attempt files. Guarded continuation accepts a checkpoint receipt submission or a resume action. A manual recovery action must name both a task and a phase. The current gate supplies the allowed typed action and its revision binding. The typed kinds are:

- `start_task`, `resume_task`, and `retry_task`: resume a task phase. Each requires both a task ID and a phase.
- `resume_host_subagent`: resume a host-subagent attempt with the binding that the driver emitted after checkpoint publication.
- `await_orchestrator`: submit a checkpoint receipt for the named `checkpoint_id`. The orchestrator then runs the returned resume action.
- `complete` and `blocked`: read the bounded status only.

In `codex_stop_v1`, each `gal pipeline` invocation runs one blocking mechanical segment. A durable coordinator under `.dev/pipeline/<plan-scope>/` records the prompt binding, current task and phase, attempt, retry state, verified evidence, pending projection transaction, checkpoint, activation digest, and next action. The segment returns at an ORCHESTRATOR checkpoint, a terminal outcome, a human-authority blocker, or an unrecoverable evidence failure. It does not wait in-process for semantic judgment.

The ORCHESTRATOR retains task-quality review, boundary-widening judgment, convergence judgment, and goal-backward verification. Before a task starts, its task-quality checkpoint must pass. Before verified progress is projected, boundary and convergence checks must pass. After the final task converges, the ORCHESTRATOR completes the `goal_backward` checkpoint. For an ORCHESTRATOR checkpoint, which the driver reports with the `await_orchestrator` action, submit a receipt bound to that checkpoint and its coordinator revision, prompt or specification hash, and commit. Then run the single typed resume action returned by the current gate. A later invocation reopens the durable coordinator.

In guarded mode, a semantic failure of a test or audit round writes a retry handoff and retries through implement fix mode. The `--submit-checkpoint-receipt` option consumes the `task_quality` and `boundary_widening` checkpoints. The `pipeline-handback-check` command consumes the `goal_backward` checkpoint.

A pre-dispatch refusal consumes one retry attempt. A format failure and an executor failure stay in the same role and consume no retry attempt. A format failure is resent up to two times and then stops at `format-repair:<phase>`. When the format repair round budget is exhausted, the phase stops at `format-repair-exhausted:<phase>`. An executor failure of a test or fix dispatch is dispatched again up to two times and then stops at `executor-failure:<phase>`. An unresolvable route of a test round stops at `executor-failure:test` at once.

For routed headless execution under `legacy_interactive`, an eligible pre-commit task boundary failure enters one boundary repair round per task attempt. Eligibility requires a `completed` implement dispatch, a recorded clean baseline, no OPEN `IMPLEMENT` retry handoff, and no applicable Boundary Widening Protocol exception. The executor runs in implement fix mode and restores the listed out-of-allowlist paths to `HEAD`, deletes listed untracked paths, and retains a listed path only when the task needs it, explaining that in its receipt. Allowlisted files must remain unchanged. When such a round changes them, the inverse guard `boundary-repair-touched-scope` runs the task boundary check in the same process. If the check passes, GAL accepts the round, logs an `accepted` event, and continues. If the check does not pass, GAL logs the event, preserves output, and returns an error. The check does not pass when a changed or untracked path is outside the allowlist, when the prompt names no allowlist, or when `git` cannot list the changes. The TEST stage and the full tests of finalize verify regressions afterward, so this round runs no full test. A passing boundary re-check resolves the handoff and continues the task. Otherwise, the pipeline follows the handback rules in the `gal-pipeline` contract.

Use this guarded segment flow when reading coordinator status and recovery actions:

```text
pipeline entry
  -> recover pending projection journal
       -> third-hash conflict: preserve target and stop
  -> check pinned executable proof
       -> missing or mismatch: self-bootstrap checkpoint and return
            -> bootstrap root checkout and resume through authorized action
  -> fresh bound preflight pass
       -> fail or missing: stop before provider start or authority mutation
  -> task-quality checkpoint
       -> rejected: stop before task work
  -> dispatch and validate attempt evidence
       -> incomplete or conflicting: typed evidence failure
  -> ORCHESTRATOR checkpoint, when required
       -> submit bound receipt and invoke typed resume action
  -> one typed transition
       -> retry / next task / task complete
       -> human-required or terminal failure
  -> after the final task, goal_backward checkpoint
       -> goal-verified or terminal verification failure
```

At a journal recovery step, GAL applies a staged replacement only when the target still matches its recorded old hash. It records an already-applied replacement when the target matches the new hash. A third hash stops recovery and preserves the target. The coordinator advances only after the journal records the projection as committed. A missing, stale, failed, malformed, or unwritable fresh preflight receipt stops before provider start or authority mutation. A live owner is attached read-only. A matching orphan resumes from verified durable state. Unknown or conflicting ownership stops with a typed conflict.

The pipeline processes tasks sequentially through task-quality review, implementation and a task commit, independent verification testing, audit review, three-surface convergence, and handback inspection. Following each converged task, the handback checker returns the next action. After all tasks converge, the ORCHESTRATOR performs goal-backward verification in process. After a fresh, verified `goal-verified` receipt, the pipeline runs `/gal finalize` as the last node, so one normal invocation ends in a landed plan or in a specific stop. Operator intervention is required only when a typed human-required decision, an outstanding Owner Acceptance row, or another binding stop rule calls for it. Pipeline startup is never acceptance evidence. A read-only terminal-reverify never chains into finalize.

For a `continue` decision, the handback action is `/gal pipeline <prompt> from T-NN [stop-at T-MM]`. The optional `stop-at` target remains in the action while it is pending. The checker accepts only this closed workflow grammar and the named recovery actions. Terminal decisions use `continue_action: none`. The form `gal.exe pipeline <prompt> from T-NN` is not a valid CLI invocation.

Retry rounds require updated authorization and concrete code modifications. Following a semantic test or audit failure, the pipeline records an unresolved retry handoff note and re-dispatches the implementation worker with the `--fix` flag. If the subsequent attempt repeats identical goals, handoff notes, file allowlists, and contracts, the retry is rejected before execution starts. If the executor exits cleanly without modifying allowlisted files, the round fails with `fix-round-no-change`, since updating prompt logs or receipts alone does not constitute substantive work.

The pipeline halts when an unresolved blocker requires a human decision, a task reaches the three-failure retry limit, repository branches diverge, scope boundaries are challenged, or goal-gap checks fail. In guarded mode, these outcomes are returned as typed handbacks or terminal statuses. Goal verification returns `goal-verified` only after its receipt passes. `human-required`, `retry-ceiling`, `stop-at`, `design-defect`, `format-repair`, `gal-defect`, and terminal verification failure stop the pipeline and do not carry an executable continuation action. A `format-repair` decision does not authorize a voluntary final response. Every `human-required` stop writes one handback block that carries `What to check`, `Expected result`, and `Pass/fail rule`, in addition to `Next human step`, so the owner can decide pass or fail from the block alone. The self-driving pipeline is exempt from the interactive working-hours Hard Stop. Runtime cutoffs produce interruption notes and recovery-only resume markers without generating approvals or authorizing a final response.

To recover from a legacy interruption, resolve the root cause and rerun the same `/gal pipeline` command. To recover a guarded interruption, reopen the same prompt and coordinator with the authorized typed action. GAL resumes only when the activation digest and attempt identity match. Unknown ownership or conflicting identity requires human resolution and never authorizes automatic reclaim, process termination, or redispatch. If replay detection rejected an earlier attempt, update the handoff notes with distinct remediation details. Completed tasks are preserved and skipped automatically on subsequent runs.

#### Pipeline Termination Archive

A pipeline run truly ends at `goal-verified`, at `design-defect`, or when the owner abandons a resumable stop. Each ended run has one ZIP file in the primary checkout, at `.dev/reports/evidences/<UTC end time>__<plan>__<run-or-entry-ID>.zip`. The name is the same from a linked worktree and from the primary checkout. Find the record of a run by its end time, plan name, and ID.

`human-required`, `retry-ceiling`, `stop-at`, `gal-defect`, and `format-repair` are resumable. They keep the run records and create no ZIP.

`gal pipeline-handback-check` archives after it writes the receipt of a `goal-verified` or `design-defect` decision. It saves the terminal record, publishes and verifies the ZIP, removes the records of this run under `.dev/pipeline/`, and prints `evidence_zip`. A guarded driver that reaches either end saves the terminal record only when the handback receipt of the same decision is already written. Otherwise it prints `terminal_record: deferred to pipeline-handback-check` with the run ID, and the handback check saves the record. Run the handback check after the driver. An archive failure does not change the decision or its exit code.

Cleanup removes only files that the verified ZIP lists and whose bytes did not change. It keeps plans, prompts, outputs outside `.dev/pipeline/`, lock nodes, and paths that a newer run may have reused. It reports each kept record as `cleanup_incomplete`. A later retry finishes the remaining files from the same ZIP, with the same name and end time.

After cleanup, run the same handback check again. For `goal-verified`, it writes the archived receipt to the receipt path again. For `design-defect`, it only prints the archived receipt, which authorizes nothing.

Use these commands to archive on request. Each failure prints the ID and a retry command.

| Case | Command |
| --- | --- |
| A run with a terminal record, after an interruption | `gal finalize-check <prompt> --archive --boundary pipeline-terminal --run <run-id>` |
| The owner abandons a resumable stop | `gal finalize-check <prompt> --archive --boundary pipeline-terminal --run <run-id> --abandon` |
| A refused preflight chain that never bound a run | `gal finalize-check <prompt> --archive --boundary pipeline-terminal --entry-operation <root-op-id>` |

Archive never infers a terminal record. A `gal` version older than this boundary treats an unknown `pipeline-terminal` closure as closing the whole worktree, so it fails closed.

#### Controlled Recovery of Interrupted Operations

A guarded run can recover two interrupted operations explicitly. They are a Cargo regression that ran before TEST and an IMPLEMENT `--fix` round. Ordinary resubmission of the same command still stops. Recovery is one pair of options that always travel together: `--recover-attempt <attempt-id>` and `--recovery-evidence <path>`. Each option needs a non-empty value and may appear once. The pair applies only to `--phase test` for a regression, or to `--phase implement --fix` for a fix round. GAL refuses a lone option, any other phase, `--close`, `--abandon`, the route overrides `--executor`, `--model`, and `--effort`, and any mix with another action. The pair also needs a `codex_stop_v1` coordinator for the plan. A `legacy_interactive` run has none, so GAL refuses the pair there.

The evidence file is a request and never proof. Its path must be exactly `.dev/pipeline/<plan-scope>/<task-id>/recovery/<attempt-id>.json`. The file holds a closed `investigation_v1` JSON object with `schema_version` 1, `record_kind`, `predecessor_attempt_id`, `expected_revision`, `operation_key`, `binding_digest`, a non-empty `reason`, and a non-empty `refs` list. Each ref has a `kind` of `claim`, `started`, `result`, `terminal`, `stdout`, or `stderr`, a repo-relative `path`, and the `sha256` of that file. The path must equal the runtime-derived location `.dev/pipeline/<plan-scope>/<task-id>/operations/<operation-key>/<attempt-id>/<file>`. GAL refuses unknown fields. The file carries no outcome, cleanup, or provider facts. Its `reason` text grants no environment exemption and no automatic retry.

GAL ignores what the file asserts. Under plan-wide operation custody, it reads the original records itself and checks every hash, the binding, the owner, the driver envelope, and the original lineage. A recovery is eligible only when every condition below holds:

- The original operation never started, or the original runtime ended a regression after it rejected the start evidence and confirmed that its Windows job or Unix process group is empty. Only a regression may use the second case. A fix needs a recorded `not_started` result that precedes the provider call.
- The binding matches the predecessor exactly. That covers the canonical worktree and prompt, run, task, phase, full commit, complete argv or fix authority hash, baseline, prompt hash, and execution binding.
- The coordinator is still at the revision named in the request, the driver envelope is still open, and no live owner holds the claim.
- No successor exists for the original lineage, and no retry ceiling, manual stop, design stop, unconsumed checkpoint, or pending host custody applies.

These cases stay stopped. GAL changes and deletes nothing and starts no provider or TESTER for them:

- A completed Cargo run with a nonzero or code-less exit. It stays a failure.
- A live owner, a wait error, a parent death, a bare death observation, unclear cleanup, or an insufficient legacy record.
- A fix that started, including any fix past the provider boundary or a host OPEN. Host close needs no `--fix` and consumes neither the fingerprint nor the lineage again.
- A run that finished normally and closed its envelope, or a prompt that changed after the original claim.
- Missing, corrupt, or misbound records. The refusal names the missing fact, for example `recovery result.json unavailable` or `recovery terminal outcome is not trusted`.

When every condition holds, GAL creates exactly one successor for the original lineage with `create_new` at `.dev/pipeline/<plan-scope>/<task-id>/operations/<operation-key>/lineages/<original-lineage-id>/successor.json`. It retires only the matching driver envelope, sets resume for the same task and phase, and raises the coordinator revision by one. Then it runs the operation once and prints `recovery successor created`. Retry counts, stop reasons, last verified evidence, checkpoints, and the predecessor files keep their bytes. A second request for the same lineage, through the original or the successor attempt ID, fails with `recovery successor already exists`. Any refusal leaves the coordinator bytes unchanged and starts nothing.

The five operations below cover the five gaps. An unsupported combination keeps its existing refusal.

| Operation | Entry | Support |
| --- | --- | --- |
| Complete ordered regressions before TEST | `gal pipeline <prompt> --task T-NN --phase test` | `legacy_interactive` and `codex_stop_v1`, routed and host-subagent. The entry takes its test result from `gal test-run --mode task`. Each case unit and command unit has a limit of 300 seconds including setup and cleanup. See Test Engine below. |
| Successor for a fix that never launched | `--phase implement --fix` with the pair | `codex_stop_v1` only. Routed and host-subagent follow the same rules, and a host OPEN never proves non-launch. A fix does not depend on the acceptance mode. |
| Recovery of an interrupted regression | `--phase test` with the pair | `codex_stop_v1` and a legacy acceptance only. A versioned acceptance fails with `scope-gap: versioned recovery requires bounded successor binding` before any custody, successor, or coordinator write. |
| Handback of declared tasks and scopes | `gal pipeline-handback-check <prompt>` | Every profile and dispatch mode. See the required evidence rules below. |
| Verification Map parsing | `gal prompt-check`, `gal refining-check` | Every profile and dispatch mode. See the Map rule under Verification and Review Contracts. |

The two examples below start from a blank fixture. The negative example needs no setup. The tested command writes nothing and starts nothing.

```text
mkdir fixture && cd fixture
mkdir -p .dev/plans
printf '# Plan\n' > .dev/plans/example.prompt.md
gal pipeline .dev/plans/example.prompt.md --task <task-id> --phase test --recover-attempt fixture
```

The command exits nonzero and stderr contains `--recover-attempt and --recovery-evidence must be paired`. Giving only `--recovery-evidence fixture` produces the same refusal. No `test.log` appears under `.dev/pipeline/example/<task-id>/`.

The positive example needs a predecessor whose runtime records show that the fix never reached the provider. The public test `guarded_fix_recovery_consumes_one_successor_only_for_a_never_started_fix` builds that fixture in a temporary Git repository. It runs one failing guarded fix, then rewrites `result.json` and `terminal.json` of that attempt to a `not_started` outcome, because no public entry stops a fix before the provider. An operator never edits records. With `<attempt-id>` and `<operation-key>` read from `.dev/pipeline/continuity/<task-id>/operations/`, write the request file:

```json
{"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":"<attempt-id>","expected_revision":<coordinator revision>,"operation_key":"<operation-key>","binding_digest":"<operation-key>","reason":"the fix did not reach the provider","refs":[{"kind":"claim","path":".dev/pipeline/continuity/<task-id>/operations/<operation-key>/<attempt-id>/claim.json","sha256":"<sha256 of claim.json>"},{"kind":"result","path":".dev/pipeline/continuity/<task-id>/operations/<operation-key>/<attempt-id>/result.json","sha256":"<sha256 of result.json>"},{"kind":"terminal","path":".dev/pipeline/continuity/<task-id>/operations/<operation-key>/<attempt-id>/terminal.json","sha256":"<sha256 of terminal.json>"}]}
```

Save it as `.dev/pipeline/continuity/<task-id>/recovery/<attempt-id>.json` and run the pair:

```text
gal pipeline --require-codex-stop-v1 .dev/plans/continuity.prompt.md --phase implement --fix --recover-attempt <attempt-id> --recovery-evidence .dev/pipeline/continuity/<task-id>/recovery/<attempt-id>.json
```

The command exits 0 and prints `recovery successor created`. A new attempt directory and `lineages/<attempt-id>/successor.json` appear, the provider starts once, and the predecessor files keep their bytes. Repeating the command exits nonzero with `recovery successor already exists`. For a regression, use `--phase test` without `--fix`. On a predecessor that did start, the same command fails with `recovery terminal outcome is not trusted`.

#### Handback Dispatch Evidence

The handback checker reads dispatch logs from the scope directory of every declared task and from the plan-level `finalize-review` directory when it exists or holds required evidence. For each task phase it judges the latest attempt by that attempt's own recorded dispatch mode. A plan may therefore mix routed and host-subagent attempts. The checker does not require all evidence to match one mode. Superseded attempts are not evidence. Phases that hold a host-subagent attempt order attempts by start time, and other phases order them by file name. The checker also scans every retained attempt for a missing `executor` header, for a `host` header or `host-subagent` executor, and for malformed files. A retained host attempt in any position still needs the single marker described below. The pin and the attempt records are the only inputs. The checker does not read the live executor route, so a changed, absent, or malformed live route never invalidates otherwise valid evidence.

The latest attempt must have one of these shapes:

- A routed attempt has no `host` header and an `executor` header that is not `host-subagent`.
- A host attempt has the `host-subagent` executor and a `host` header equal to the pinned host.

A routed attempt is accepted when it has a routed executor and no `host` header. A routed attempt without a `route_digest` header is accepted as routed evidence. A `route_digest` header that is present but malformed is rejected, and so is a routed executor that carries a `host` header. A host attempt is accepted only when the pin names a host that equals its `host` header. That host attempt must be valid completed host evidence, and the prompt must carry the single `Verification Independence: DEGRADED_HOST_SUBAGENT` marker. A pin without a host, a host that differs from the pinned host, and a missing marker each reject a host attempt. The task TEST recovery described below also permits a qualifying routed failure to use the pinned host with matching evidence. With no pin, only routed attempts are accepted.

The pin mode selects only the reason code of a rejected attempt. A rejection under a routed pin reports `mode-mismatch`, and a rejection under a host-subagent pin reports `executor-mismatch`. The mode does not decide which attempts are accepted.

A witness is required only when the latest attempt ended in `no-writeback`. The witness depends on the kind of attempt:

- A routed `no-writeback` attempt passes only when an earlier completed routed attempt for the same task phase provides the witness. The witness must have no `host` header, must be complete, and must be valid under the same pin and phase rules. A host-subagent attempt never serves as a routed witness.
- A host `no-writeback` attempt passes only in the `implement` phase and only when the committed-task witness holds. [Host-Subagent Dispatch](#host-subagent-dispatch) lists its conditions. An earlier completed `implement` attempt that serves as its anchor must also match the pin and route rules above. A host `no-writeback` attempt in any other phase is never accepted.

The latest attempt fails with `not-completed` when it is an unterminated `started` marker, has incomplete v2 bindings, or is a host attempt that is not valid completed host evidence and did not end in `no-writeback`. A valid host attempt is completed and carries valid host, session, model, attempt, tier, and effort fields. Other noncompleted routed terminal states follow the converge-check recovery rule and add no issue.

The failure summary line `host_dispatch_evidence: fail` is byte-stable. Each detected failure adds one issue line with this grammar: `host_dispatch_evidence_issue: task=<task|unknown> phase=<phase|unknown> reason=<reason>`. Issue lines sort by task, then phase, then reason text, and an exact repeat collapses into one line. Host evidence is judged per task phase, so the issue set does not depend on directory order. A field is `unknown` only when the failed read cannot establish it:

- A missing pin is legacy, and a missing or duplicated independence marker is not an error by itself. Without host evidence, neither produces an issue. With host evidence, each task phase that holds it reports `mode-mismatch`.
- A malformed pin with host evidence reports `mode-mismatch` for each task phase that holds it. A malformed pin with no host attempt in an existing plan scope reports one issue with `unknown` for both fields.
- A phase name that is not a dispatch phase reports `mode-mismatch` for its task. The phase field carries that name. Each byte other than a letter, digit, hyphen, or underscore is percent-encoded as `%XX`, so `two words` reads `two%20words`. An empty name establishes no phase, and its phase field is `unknown`.
- A directory entry whose type cannot be read carries its entry name and phase `unknown`.

The only supported reason codes are listed below.

- `executor-mismatch`: under a host-subagent pin, the latest attempt is neither a host attempt of the pinned host nor a routed `finalize-review` attempt.
- `mode-mismatch`: the latest attempt contradicts a routed pin, or the pin cannot support host evidence. This includes a `host` header or `host-subagent` executor that does not match the pinned host, retained host evidence with a missing or malformed pin, host evidence without the single independence marker, a phase name that is not a dispatch phase, and a malformed pin with no host attempt.
- `not-completed`: the latest attempt is an unterminated `started` marker, has incomplete v2 bindings, or is a host attempt that is not valid completed host evidence and did not end in `no-writeback`.
- `no-writeback-without-witness`: the latest attempt ended in `no-writeback` and has no witness. For a routed attempt, no earlier valid completed routed attempt for the same task phase exists. For a host attempt, the phase is not `implement` or the committed-task witness does not hold. A host `no-writeback` attempt reports this reason instead of `not-completed`.
- `malformed-log`: a dispatch log in a task directory has a missing or malformed header, or a retained attempt has no `executor` header. An attempt without an `executor` header reports only `malformed-log` and never counts as a witness. The phase comes from the file name when it names a dispatch phase and is `unknown` otherwise.
- `unreadable-log-directory`: a read failed for a reason other than a missing path. A plan scope that cannot be resolved or read, and a scope entry that cannot be read, carry `unknown` for both fields. A task directory or its `host-attempts` directory that cannot be read carries its task and phase `unknown`. A missing plan scope produces no issue.
- `unexpected-dispatch-scope`: a directory under the plan scope that no declared task or lifecycle scope names holds formal dispatch logs, a GAL log header, or a host attempt directory.
- `required-attempt-missing`: a required attempt has no matching log, or the required scope or phase has no log at all.
- `evidence-chain-invalid`: the required evidence is unreadable, malformed, forked, has a gap, or has a mismatched binding or accepted-evidence reference.
- `legacy-expected-only`: under a pin, only a legacy v1 expected record announces the latest attempt, so it carries no required obligation.

#### Required Dispatch Evidence

Handback judges declared scopes only. These are the checked and unchecked `T-NN` tasks of the execution prompt, the `finalize-review` lifecycle scope, and every scope that holds required evidence. A directory under the plan scope that is not declared is auxiliary output, such as `goal-verification` or a plain `test.log`. It forms no task and cannot invent one. It fails only when it holds formal dispatch logs, a GAL log header, or a host attempt directory, and then the reason is `unexpected-dispatch-scope`. A real log of a declared task still goes through the strict scanner, so a malformed log still fails. A scope path that is a link or leaves the worktree fails with `unreadable-log-directory`.

A pipeline run publishes required v2 evidence before any backend call or host OPEN. The records sit in the Git common-directory evidence store. Each provider attempt gets an `attempt-expected` record with `source_version` 2 and a `route-disposition` record. Both join one chain per canonical worktree, prompt, run, scope, and phase. The first sequence number is 1, and each record links the record before it. A publication failure, a conflict, an unknown predecessor, or a replayed publication means no launch. Close, abandon, and reconcile add no obligation. An interrupted attempt keeps its obligation and needs a newly authorized attempt.

Handback selects the latest required attempt of each scope and phase by sequence and requires its unique matching log and its disposition. A missing newest log, or a missing required scope, fails and never falls back to an older success. A genuine no-routing dispatch records a non-model text disposition with no expected record. A documentation checkpoint records a non-required disposition that links its accepted evidence. Neither can satisfy or hide an earlier required obligation, and each needs its own proof, not a model log. A disposition alone never proves success. Direct dispatch and invoke keep their v1 evidence. Documentation selection, the version binding of finalize review, Protected Paths, and the terminal recheck stay as they were.

A manual finalize that has no pin uses a fixed evidence identity. The identity is the run `plan-evidence-` plus the SHA-256 of the canonical Git common directory, worktree, and prompt path. HEAD, prompt content, attempt, and time are not part of it, so a new commit keeps the identity. This path creates no pin, no guarded or host authority, and no usage operation. A pinned run first publishes an immutable `pipeline-run-binding` record in that fixed namespace and then publishes its expected records under the pinned run. A reader validates the binding and never creates one. Unreadable or malformed evidence, or a missing pin beside an existing binding, coordinator, or host custody, stops instead of falling back to the manual identity. Finalize review is the only exception. After archive cleanup removes the pin of an ended run, finalize review reads that pin from the verified success handoff and its ZIP, the same source that verification readers use. It dispatches under that pin only when an existing binding names its `run_id`. A run that is not archived yet, an archive that fails verification or holds no pin, and an archived pin that no binding names each still stop. Task phases never read an archived pin. `gal pipeline-preflight` still refuses a `run_id` switch beside a bound chain or required evidence with `pin-switch-refused: <reason> (existing run <id>)`. A host or dispatch mode switch within one `run_id` is accepted, and the superseded pin is published in the fixed plan namespace as an immutable `pipeline-pin-history` record with a `pinhist-` record ID. The record contains `run_id`, `host`, `dispatch_mode`, `effective_from_unix` inclusive, and `effective_until_unix` exclusive. The first window starts at 0. The checker judges each attempt by the pin in effect at its `timestamp_start`. For a run that switched before this contract, `gal pipeline-preflight` with `--record-prior-pin` and `--effective-until` is a one-off owner recovery that takes the retained receipt, requires the same `run_id`, and stores the receipt SHA-256. Attempt logs are never edited to change a recorded host. The binding grants no switch, reset, or unlock authority.

#### Retry Ceiling Evidence

The retry-ceiling decision reads `Current Task`, `Test Retry Count`, and `Review Retry Count` from the execution prompt's `## Status` section. It returns `retry-ceiling` only when three conditions hold. `Current Task` names a task, either documented counter is exactly `3`, and a `Retry Handoff` heading for that same task has the status `OPEN`. A cleared cursor never triggers the rule. The status line `Status: OPEN` or `- Status: OPEN` matches without regard to ASCII case. The status must sit inside the handoff block, which ends at the next heading of level one to four. A status line in a later section never belongs to an earlier handoff. A counter below `3`, a handoff for another task, or a `RESOLVED` handoff does not satisfy the rule. The handoff block needs no counter. Generic retry counters and `Security Retry Count` are not sources for this decision.

### One-Shot Generic Invocation

Use `gal invoke --executor <id> [--model <id>] [--effort <value>]` for one role-neutral task. Supply exactly one task source with `--task`, `--task-file`, `--stdin`, or `-- <text>`. The call resolves an explicit route for this invocation and does not change `config.json` or later defaults. Input must be non-empty valid UTF-8 no larger than 1 MiB. Relative task-file paths resolve from the caller's current directory, independently of `--workdir`.

The executor's stdout is the task result. Stderr carries diagnostics and the terminal JSON summary. Each output stream stores at most 16 MiB on disk and retains a 1 MiB in-memory tail. GAL continues draining after the storage cap, counts discarded bytes, and marks truncated logs. Empty stdout with exit code 0 is a valid empty result. A parent wait timeout leaves the invocation active for status or termination recovery. GAL preserves its identity and route and does not start a replacement automatically.

Generic invocation has no role, pipeline task identity, receipt, or planning authority. Use `/gal pipeline` for governed workflow work and its phase contracts, evidence, and write-back checks. See [Generic Invocation](architecture.md#generic-invocation) for the transport and evidence boundaries.

### Task Execution Cycle and Roles

Within each task, the pipeline follows a strict execution loop: task validation, cursor update, code implementation, reconciliation, commit creation, testing, auditing, and convergence. The ORCHESTRATOR oversees task validation, creates standard Git commits, updates tracking cursors, and determines finalization readiness.

- **Task Validation**: The ORCHESTRATOR checks task criteria against `plugins/gal-core/conventions/task-quality.md`. If required criteria are missing, the pipeline halts before dispatch until a task producer supplies them and the plan passes the check.
- **Implementation**: The `CODER` receives the task specification, agent contract, and repository context. It modifies only allowlisted files and returns an execution log without creating Git commits.
- **Reconciliation and Commit**: The ORCHESTRATOR verifies that modified files match allowlists, runs `gal boundary-check`, and creates a `Task Final Commit` using standard `git commit`.
- **Testing**: The `TESTER` evaluates the `Task Final Commit`, executes test cases matching `TP-NN` definitions, and records results under `## Test Results`. The tester creates no commits.
- **Auditing**: The `AUDITOR` inspects changes across the `Task Base Commit..Task Final Commit` range, appending evidence-backed findings under `## Review Results`.
- **Convergence**: The ORCHESTRATOR evaluates outputs and receipts. If discrepancies appear, it re-dispatches the responsible role. If a test or audit round reports a semantic failure, it re-dispatches implementation using `--fix`, recording resulting changes under an updated `Task Final Commit`.

Roles operate independently. Dispatched workers never receive internal handoff notes, raw diffs, or receipts generated by other roles.

### Quickfix Lane

The quickfix lane repairs a small failing project check without a plan file and without finalize. The contract is [`gal-quickfix`](../plugins/gal-core/commands/gal-quickfix/SKILL.template.md). Invoke it as `$gal-quickfix`.

Choose it over `/planning` when one or more project check commands in `.dev/project.md` fail and the repair fits the limits. The limits are `maxFiles`, `maxLines`, and `maxAttempts` under the `quickfix` key, described in [Configuration](configuration.md#quickfix-lane-quickfix). The repair must not touch dependency files. A repair that touches a Protected Path requires architect review after the project checks pass. No `/gal pipeline` run may be active. Use `/planning` when the repair needs a design decision or exceeds a limit.

The lane runs on Claude Code (`--host claude`) and Codex (`--host codex`). The sequence is:

1. Reproduce the failure with `gal quickfix-check --receipt <path>` and confirm that at least one project check fails. If none fails, report that and stop.
2. Open an attempt with `gal quickfix-run --open --host <claude|codex>`.
3. Spawn one host subagent on the printed model to make the repair.
4. Close the attempt with `gal quickfix-run --close <attempt> --session <host>:<id>`. The close step measures the change between two working-tree snapshots and runs the gate on the real working tree, not on a copy.
5. If close reports `QUICKFIX: arch-review-required`, spawn a separate architect subagent on `ARCH_MODEL` using the same host. Include the `<attempt>` ID in its prompt. Have it read `ARCH_SPEC` with a tool and make no changes outside `.dev/`. It writes its findings and one verdict line (`Verdict: APPROVE`, `Verdict: REVISE`, or `Verdict: REJECT`) to `.dev/pipeline/quickfix/<attempt>/arch-review.receipt.md`. Then run `gal quickfix-run --arch-review <attempt> --session <host>:<id>` with the architect's session reference. If close already reports `completed`, skip this step.
6. Report the result to the owner. If review reports `arch-review-fail`, do not commit. Report the findings so the owner can decide whether to revert or escalate to `/planning`.
7. If the attempt is `completed` and the owner confirms, run `gal quickfix-run --commit <attempt>`. Commit rechecks both the close receipt and any required architect receipt.
8. After the owner confirms again, run `gal quickfix-run --merge <attempt>`.

The reproduce check selects tests from the diff of `refs/gal/last-good` to HEAD plus the uncommitted changes from HEAD to the working directory, under the same rule as finalize. If `refs/gal/last-good` is missing or is not an ancestor of HEAD, the check runs every unit, and the receipt states why. The check hands test commands to the test engine internally, limits each test unit to 300 seconds, and reports the complete problem list. Non-test commands run unchanged. Non-compile commands such as `cargo fmt --check` and the writing checks are each limited to 300 seconds, and compile commands such as `cargo clippy` are not bound by that limit. A re-verify after a fix runs only the prior failures and the tests the fix diff affects.

An attempt waiting for architect review blocks another `--open`. A missing session record or verdict leaves `arch-review-required` in place for retry. Other review refusals include `arch-review-not-required`, `session-invalid`, `model-tier-mismatch`, `head-moved`, and `snapshot-changed`. See the command contract for how to handle each result.

A quickfix commit lands on the branch `quickfix/<attempt>`. It holds only the files changed during the attempt and never anything under `.dev/`. Working-tree changes the attempt did not make stay in place. The commit and close output lists them as `OUTSIDE:` lines. The merge is a plain `git merge` into the original branch.

### Finalization: Artifact Persistence and Cleanup

The `/gal finalize` command coordinates the formal completion of a goal-verified plan. Its full `gal finalize-check` gate checks repository-level commands, naming, adapter stability, documentation links, state bounds, and a clean working tree. It does not re-evaluate each task. The gate changes no code or documentation and writes only its verification receipt. A failed full-mode row is a hard stop and is not format-repaired. After finalize writes its managed content, only a fresh, bound `hygiene-only` receipt whose failed or not-run rows are all eligible catalogued `format` rows can use bounded format recovery. The shared invocation budget is two rounds, and each repair requires a fresh verified gate rerun.

**Entry paths**:

- Path A: the owner asks for `/gal finalize`, and the handback receipt carries `decision: goal-verified` with `voluntary_response_authorized: true`. Every resume after a finalize stop uses this path.
- Path B: normal `/gal pipeline` completion. The pipeline produced and verified the same receipt in the same invocation, then enters finalize itself. No second command and no routine confirmation before merge or deletion are needed.
- A stored receipt, a status line, or a prior final response never starts finalize. Both paths keep the full-mode gate, review stops, conflict rules, executor-output custody, hygiene gates, and the no-push rule.

**Owner Acceptance**: Human acceptance is separate from landing authority. Before any substantive finalize work, finalize reads the `## Owner Acceptance` table and the `#### Owner Acceptance Evidence` table under `### Handoff Notes`.

- No table, no rows, or every row recorded as `accepted` or `waived`: finalize continues without an approval prompt.
- Any outstanding row: finalize shows the rows verbatim, writes an `Interrupted Phase — finalize / ACCEPTANCE` marker, and stops. The marker lists the rows, what to check, the expected result, the pass/fail rule, and the `/gal finalize` command to resume with.
- The owner's explicit confirmation of the displayed rows is recorded as `accepted`. An explicit waiver that names the rows is recorded as `waived` and is never reported as a measured pass. A bare finalize request or a resume instruction is neither.
- Before merge, or before teardown and deletion when the plan is already on the main branch, finalize rechecks the accepted targets. A material change to an accepted criterion or target requires renewed acceptance of the affected rows. Unrelated metadata or documentation changes do not.

**Test scope and rounds**: Full mode never runs a declared whole-suite `cargo test` command, and it runs the non-test authoritative commands unchanged. Round 1 selects tests from the branch diff, the workspace consumers of the changed packages, and the Acceptance commands of each task. It reuses the TEST results of a task when the task-level evidence query passes on the HEAD tree. The selected units run through the test engine. A failed unit does not stop the others and does not run again in the same round. A unit that already passed with the same evidence identity is cited and not launched. Each test unit is limited to 300 seconds, and a unit over that limit is a `timeout` failure. Each non-test command that does not compile, such as `cargo fmt --check` or a writing check, has the same limit. A build failure, a failure with no named case, or an unavailable selection is a `fail` or `not-run` row whose summary starts with `BLOCKER`. A run reports every failure at once with its unit, engine issue kind, and output path, followed by the receipt path and the next step. When a run has several failures, one `finalize-failure-list` row holds all of them. The fixer receives the complete list and fixes every listed failure in one batch before round 2.

Every round is recorded in the round ledger, and one plan, or all members of one branch together, gets at most three rounds. [Resolving Finalize Gate Failures](#resolving-finalize-gate-failures) describes the ledger, the selection of each round, and the stops. The whole suite is never a retry for a failure.

**Gate progress**: Full mode writes its progress to stderr. Stdout and the receipt keep their format. Each gate step writes `FINALIZE_PROGRESS: step=<name> start` before it runs and `FINALIZE_PROGRESS: step=<name> elapsed_ms=<n>` after it ends. The steps are `verification-selection`, `selected-commands`, `tests`, `verification-reselection`, `sync-idempotency`, and `finalize-mode`. While the tests run, the gate writes `FINALIZE_PROGRESS: tests <done>/<total>` when the run starts and after each heartbeat of the test engine. When a unit ends without a pass, the gate writes `FINALIZE_UNIT_FAIL: <unit_id> <kind>` at once, and the other units continue. The test engine writes the same event as `TEST_RUN_UNIT_FAIL: <unit_id> <kind>` for every caller. The receipt remains the record of the result.

**Gate receipt**: Full mode writes the receipt twice. Before its first step, the gate replaces any receipt at the receipt path with a failed receipt whose only row is `gate-run`, in state `not-run`, with a summary that starts with `BLOCKER finalize-gate-interrupted`. When the gate ends, the receipt of the result replaces it, for a pass and for a failure. A gate that is stopped from the outside therefore leaves the `gate-run` receipt, and an earlier passing receipt at the same path never stands for it. When git would list the receipt as an untracked file, the gate removes it before the `working-tree-clean` check and writes the result afterward.

Round 1 runs the whole suite when the finalize diff changes `Cargo.lock`, `rust-toolchain`, `rust-toolchain.toml`, the root `Cargo.toml`, `.cargo/config`, or `.cargo/config.toml`, or when the owner sets `GAL_FINALIZE_FULL_SUITE=1` for that run. A root `Cargo.lock` that only changes workspace member versions does not trigger it. Other `Cargo.lock` diffs, a nested `Cargo.lock`, a root `Cargo.lock` that exists on only one side, and a `Cargo.lock` that cannot be read or parsed still trigger it. A `Cargo.toml` in a subdirectory does not trigger it. That run uses the same test engine, and the failure of one unit does not stop the others. Round 2 and round 3 never switch to the whole suite because of a trigger.

**Independent review**: The top-down review runs in a fresh executor chosen by the `AUDITOR` route. See [Finalize Review Route](configuration.md#finalize-review-route) for the route and the failure rules.

Full-mode `finalize-check` and `finalize-review` share command selection. Documentation checks require a clean tree, unchanged trusted configuration, a documentation-only full diff and feature-side history, and valid bound evidence for every task. Other changes or unavailable proof use the original project commands. The selection records the declared integration branch, the fixed common base, full HEAD, its tree, plan contract digest, and ordered commands. It does not record the integration branch tip. The plan declares that branch with an `Integration Branch: <name>` line in `## Status`, and a plan without it uses `main`. After the gate, finalize merges the integration branch into the feature branch and runs `gal finalize-check <prompt> --integration-merge <gate-head>`. That step reuses the gate when nothing new arrived. Otherwise it runs the checks the merge diff affects and the integration side of the history check. Its tests belong to the [test rounds](#resolving-finalize-gate-failures) of the gate. The merge step records `landing_tip:` and `merged_head:` in its receipt, which are the integration branch tip and the feature branch HEAD that it tested. A receipt carries these lines whenever the tested pair is known, including a failing receipt, so they do not prove a pass. A pass depends on the first `overall:` line of the receipt. Before the merge into the integration branch, run `gal finalize-check <prompt> --landing-ready` with the same `--scope` as the merge step. This check is read-only. It writes no receipt or ledger and runs no test. It passes only when the first `overall:` line is exactly `overall: pass`, the integration branch tip is still `landing_tip:` and the feature branch HEAD is still `merged_head:`. Otherwise it reports `BLOCKER finalize-landing-stale`. When `merged_head` is an ancestor of HEAD and HEAD has no non-merge commit after `merged_head` that the integration branch lacks, merge the integration branch into the feature branch again, then run the merge step again with `merged_head` as the gate HEAD. In every other case, run the full gate again. Finalize then merges with `git merge <merged_head>` from the integration branch checkout, so the integration branch receives only the tested result. After that merge, it confirms that the new integration branch tip contains `merged_head` and has the tree of `merged_head`. After a fast-forward, the tip is `merged_head` itself. When the confirmation fails, finalize stops and does not reset the integration branch. With several members, the check runs once, with the prompt of the first member. The gate runs the selected commands. The reviewer runs no command and reads the gate's restricted raw evidence view instead.

The full-mode gate writes that view to `.dev/pipeline/<plan-slug>/finalize-review/evidence-view.md`. The view holds the selection binding with HEAD, tree, and common base, the non-test commands, the engine stages and test units by ledger round, and the fixed-range diff. It holds no verdict. The engine stages show the output of the build, `cargo metadata`, sysroot, and `--ignored` case listing processes that each run records. A run that reuses a build records no build output of its own. A unit that passed in an earlier round and did not run again shows that round and its HEAD. A cited unit shows the originally tested commit, the original build ID, and the output hashes.

- The diff budget is 2,097,152 B. The diff leaves out only `.dev/state.md` and the `.md` files under `.dev/plans/`. The view lists each excluded path with its byte count and reason, and its binding records them as `excluded_workflow_state`. When the remaining diff exceeds the budget, the view lists each path with its byte count instead of the diff. The reviewer then reads the fixed-range diff with Git, and the gate does not stop for this.
- The raw output budget is 4,194,304 B. A build or metadata process that exited 0, a passed command, and a passed case unit show only the name, result, byte count, and verified digest, and do not count toward the budget. A cited unit keeps its output. Failed build and metadata processes, commands, and units keep their full output. The listings and sysroot processes of every round keep their full output. So do the units without a named case that ran in the last round. Kept output counts toward the budget. When it exceeds the budget, the gate reports `BLOCKER finalize-review-evidence-over-budget` with the byte count of every command, stage process, and unit, and writes no view.
- Output that differs from its recorded digest fails the view. The review dispatch refuses a missing view, a view that changed after the review spec was produced, and a view whose binding differs from the current selection. It asks for a new `gal finalize-check` run.

Documentation L1 cites the current diff and the output of every selected documentation command, read from the gate's restricted raw evidence view. Behavior requirements retain their declared test types. After review fixes, index updates, or an integration move, rerun full-mode `finalize-check` and update any affected review conclusions. Before landing, verify that the latest selection matches the review and merge the exact reviewed commit. Project-index or projection changes use full verification unless doc-sync attribution and exact generator output prove an update limited to `## Verified Facts`, with external bytes, behavior data, and configuration unchanged. Double-render idempotency alone does not prove this exception.

- The reviewer receives the source plan's goal, requirements, success criteria, and test plan, plus the path and SHA-256 of the gate's restricted raw evidence view. It reads the branch diff and the working tree itself. Its spec carries no prompt history, receipts, or verdicts. The evidence view is the one exception to the forbidden inputs. The reviewer checks HEAD, its tree, and the common base at the start and at the end of the review, and does not approve when the binding does not match.
- Success needs a fresh non-empty receipt, an attempt log that ends in `completed`, and provider session evidence. The review is recorded as one managed `### Finalize Review <date>` block, with `Review Independence: full`.
- The finalize review dispatch follows this order, and the first condition that holds decides the result. An invalid `AUDITOR` route stops finalize. A `host-subagent` preflight pin runs the review as host-subagent even when a valid `AUDITOR` route exists, and it records `Review Independence: DEGRADED_HOST_SUBAGENT`. A valid `AUDITOR` route without that pin runs the review routed. When neither holds, finalize stops and names both fixes: re-run preflight with `host-subagent`, or configure an `AUDITOR` route.
- `Review Independence: DEGRADED_SAME_RUNTIME` is retired. `finalize-check` rejects it.
- A malformed config or route, an unavailable executor, a launch failure, a timeout, incomplete evidence, or an invalid result stops finalize with no fallback.
- The reviewer never commits, merges, tags, or deletes plan files. The orchestrator keeps doc-sync, Git operations, and lifecycle authority.

**Persistent updates**:

- Before documentation synchronization, a top-down requirement audit evaluates changes across four layers: L1 facts, L2 files, L3 wiring, and L4 trust boundaries. Findings are recorded in a `### Finalize Review <date>` table under `## Review Results`. A valid review that contains failing cells or blocking findings is delivered as evidence and does not approve landing.
- The orchestrator extracts verified knowledge into `README.md` and `docs/` in-process, under the `golem-steward` contract, and reviews the document content itself. Mechanical checks do not prove a document is correct.
- Merges to the mainline branch execute, and temporary worktrees are removed if applicable.

**Stops and recovery**: Every finalize stop leaves an `Interrupted Phase — finalize` marker in `### Handoff Notes`, and the resume action is `/gal finalize`. Never restart the ordinary pipeline on a `DONE` prompt. After a recorded merge, finalize never merges again and continues with teardown and close. In `worktree-detached` mode with `Merge state: merged` after an `update-ref` landing, before any Sequence 5 commit exists, resume first redoes moving the main working tree to the integration tip when its HEAD is not the integration tip and, with `.jj`, `@-` is not either. If an unbookmarked Sequence 5 commit already exists under `.jj`, move the bookmark with `jj bookmark set <integration> -r @-` or stop instead of running `jj new <integration>`.

**Automated conflict resolution**: If `.dev/state.md` is among the conflicted paths, finalize invokes `gal state-merge`, which merges supported disjoint rows and regions deterministically and leaves every other unmerged path untouched. If resolution succeeds, finalization continues with the remaining conflicts handled under [the bounded-index convention](../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity). If `STATE_MERGE: unresolved` is reported, finalization halts with `.dev/state.md` unchanged, and the message lists each unresolved place as `<file>:<first>-<last>` with its section, row key, and base, ours, and theirs text. If `STATE_MERGE: rollback-unconfirmed` is reported, a failed merge could not be proven to have restored the worktree and index. The repository may differ from its state before the call. Treat this result as a stop, and inspect the repository before any retry. Do not treat it as inert. Conflicts in authority-bearing files or in other paths halt finalization.

**Artifact cleanup**:

- Plan files in `.dev/plans/` are deleted only after documentation commits land and hygiene checks pass, ensuring knowledge is preserved before working drafts are removed.
- Once plans are deleted, finalize executes `gal pipeline-clean` to remove `.dev/pipeline/<plan-slug>/`.

**Evidence before deletion**:

On `main`, commit the exact plan and prompt deletions and reconstructible state-row removal before archive-bound `pipeline-clean` and before advancing `refs/gal/last-good`. Successful cleanup binds the archive ID, plan scope, and close commit range in its existing close records. Task verification and finalize share verification of that range. Old archives, unrelated changes, or unprovable ranges retain full verification without changing cleanup results.

GAL itself ends a pipeline operation only on a true pipeline termination, and `gal usage end` also ends it. A checkpoint, such as a format repair, or a retry leaves it open. The finalize operation ends before the first archive boundary. An open finalize operation blocks the archive, also when it names no owner process.

A `pipeline-clean` archive closes only its plan scope, so work on another plan in the same checkout continues. An operation of that work that is still open and names no plan, such as a planning operation, can block the verification or the archive of the archived plan. A `worktree-remove` archive closes the whole worktree.

The two-argument call `gal pipeline-clean <plan-or-prompt>` reads `run_id:` from the preflight receipt of the scope before it removes anything. If the run has an operation with no end record, the call refuses and prints each operation id with `gal usage end --operation <id> --status stopped --reason <code>`. It also refuses when the run is known and the evidence store cannot be read. A scope with no run id, or with every operation ended, is cleaned as before.

Finalize protects two deletion boundaries when the preflight receipt has a `run_id:` line. A pipeline that already archived its run removes that receipt. Finalize then runs `gal finalize-check <plan-or-prompt> --retired-run`, which reads the verified success handoff, writes nothing, and prints the same `run_id:` line. `retired_run: none` means that no run exists, and a refusal stops finalize. After a worktree archive, main archives with that worktree proof also when main has no `run_id:` line:

1. Before worktree removal, run `gal finalize-check <plan-or-prompt> --archive --run <run-id> --source-worktree <absolute-path> --boundary worktree-remove`. Retain `archive_proof_id` and `source_set_id`. When the success handoff is bound to an executable inside the worktree, this archive first copies that executable to `<git-common-dir>/gal/retained-bin/<sha256>/gal[.exe]` and marks the copy read-only. A failed copy or hash check fails the archive. Receipt and handoff checks that rehash a removed executable read this copy. Immediately before the orchestrator removes the worktree, run `gal finalize-check --verify-archive --archive-proof <worktree-proof-id> --run <run-id> --source-worktree <absolute-path> --source-set <source-set-id> --boundary worktree-remove`.
2. After main's hygiene-only receipt and closeout data are ready, run `gal finalize-check <main-plan-or-prompt> --archive --run <run-id> --source-worktree <main-absolute-path> --boundary pipeline-clean`. Add `--prior-proof <worktree-proof-id>` when a worktree proof exists. Already-on-main flows omit that flag and still build a main proof. Before plan deletion, run `gal finalize-check --verify-archive --archive-proof <main-proof-id> --run <run-id> --source-worktree <main-absolute-path> --source-set <source-set-id> --boundary pipeline-clean`. After the existing gates permit plan deletion, run `gal pipeline-clean <plan-or-prompt> --run <run-id> --archive-proof <main-proof-id>`.

The collector derives the source set from the run, scope, and registered sources. It archives plan and prompt content, receipts, diagnostics, correction evidence, and usage references. The archive set and to-delete set are recorded separately. Credentials, authorization headers, and known secret values are redacted, with original hashes and the redaction rule version retained. Archive modes grant no additional deletion authority and produce no full or hygiene-only pass receipt.

A failed archive or verification stops deletion and keeps sources. Cleanup verifies the remaining source set and digests, stopped writers, run identity, and the archive of the removed plan and prompt under the same lock as deletion. Unarchived files, changed sources, active writers, and a worktree proof used for main cleanup cause refusal. Common-dir closeout operations terminate on completion or refusal and print `terminal_operation_id:`. Proofs, verification records, and cleanup results remain under `gal/archive/v1/` in the Git common directory. Evidence and usage records remain readable there after cleanup.

When neither the preflight receipt nor `gal finalize-check <plan-or-prompt> --retired-run` gives a run, and no worktree proof exists, finalize runs no archive commands and calls `gal pipeline-clean <plan-or-prompt>` with two arguments. An unbound scope cleans as before and prints `archive: none (no-bound-run)`, with no closeout operation. A bound or unknown association returns `refused` and prints the required archive commands. The two-argument form also refuses when the Git common directory holds a worktree archive or a closure of the same scope, or when that store cannot be read. Finalize only records that refusal in its report and leaves manual cleanup to the owner. Supplying only one proof flag returns Usage. `retired_run: none` and a missing `run_id:` line are the only no-run case. A refusal of `gal finalize-check <plan-or-prompt> --retired-run` stops finalize and is never treated as a missing run. If `gal` was rebuilt after the pipeline ended and before finalize, a newer private generation of the same worktree may verify the success handoff in place of the executable that ended the pipeline. The command refuses with `success handoff executable binding mismatch` unless each of these conditions holds. The running executable is `target/gal-pipeline/bin/<sha256>/gal[.exe]` of this worktree, under the directory that its own SHA-256 names. Its build commit is a full SHA in this repository that contains the verified head. The build had no uncommitted change outside `.dev/`. The archived coordinator ended with no active attempt, no unconsumed checkpoint, and no pending projection. Receipts that this generation then writes for the plan scope, including finalize receipts, carry `rebind_source: retired-handoff` and the old and new executable paths and SHA-256 values. The handback receipt that `gal pipeline-handback-check` replays keeps its original bytes and still verifies under the rebind. Only finalize accepts a rebind. That covers `--retired-run`, `pipeline-handback-check`, the finalize gate and its documentation custody, the merge-step receipt and its `--landing-ready` read-back, and `gal doctor --verify-receipt`. It also covers `gal usage begin --phase finalize`, `gal finalize-check --archive`, `gal finalize-check --verify-archive` and `gal pipeline-clean --archive-proof`. Every other command, such as `gal format-repair` and the planning, prompt and refining checks, still refuses a different executable. The rebind guards against accidental rebuilds. It does not defend against a hostile local executable. An upgraded or packaged `gal` is not such a generation and cannot rebind. In that case, run finalize with the `gal` version that ended the pipeline.

For recovery, read the common-dir closeout record for proof identity, verification arguments, and the actual cleanup result. Source writes or reopening require a new archive and verification before deletion. An unwritable common directory produces a diagnostic and keeps original sources. If all storage fails, durable records cannot be guaranteed.

Corrections are registered with `gal usage correction --input <json-path>` after the mistake register is written. Version-1 input binds incident IDs, the correction mechanism, rule version and effective time, verification evidence references, and the register digest. Unknown rule version or effective time cannot prove recurrence. Rule applicability opportunities are not collected, so the recurrence denominator remains `unavailable`. A registration write failure does not change the original operation result.

**State recording**:

- Finalize upserts one row into the `## Recent Close-outs` table of `.dev/state.md`. The columns are `Date`, `Plan`, `Landing`, and `Result`. `Landing` is the durable-layer commit hash. The table keeps at most two rows, newest first.
- Non-blocking review findings from `### Finalize Review <date>` are copied to the `## Follow-ups` section of `.dev/state.md`. When a finalize write leaves more than five rows, the oldest rows move to `.dev/research/follow-up-backlog.md`. See `conventions/token-budget.md` for the rule.
- `/gal finalize` updates the local `refs/gal/last-good` recovery ref to the landing commit. Version release tags and their `vMAJOR.MINOR.PATCH[-PRERELEASE]` triggers are unchanged.

### Recovery Ref Migration

`gal restore` resolves `refs/gal/last-good` first. If it exists but does not resolve to a commit, restore fails closed and does not fall back. Only when the canonical ref is absent may restore consult the exact legacy migration input `refs/tags/gal-last-good`; it never guesses `HEAD`.

Without `--yes`, restore previews the selected baseline and pending changes without changing refs, `HEAD`, or the worktree. A legacy-only preview warns but does not migrate. With `--yes`, restore creates a backup branch at current `HEAD`, creates the canonical ref from the legacy commit with create-only compare-and-swap, then resets and cleans. A write failure or race stops before reset. Restore never changes the legacy tag.

For manual cleanup, first verify that `refs/gal/last-good` points to the intended commit and that recovery works. Only then remove the legacy tag locally if desired. Remote cleanup is a separate manual operation after verifying local migration and any needed remote recovery copy. GAL never deletes, pushes, or force-updates remote refs automatically. Default push, fetch, and Sync omit `refs/gal/*`; explicit custom refspecs and `git push --mirror` may transfer them.

## Headless Dispatch

### Host-Subagent Dispatch

Dispatch mode resolves from the preflight pin and route. An invalid route stops. A current-session conversational request pins `host-subagent` and overrides a valid route. Otherwise a present route selects `routed`. With no route and no pinned host, use `text`. For `finalize-review`, an invalid `AUDITOR` route stops, a `host-subagent` pin runs host-subagent, a valid `AUDITOR` route runs routed, and any other case stops. It never uses `text`. The `/gal` command recognizes the switch and return phrases documented in the [pipeline skill](../plugins/gal-core/commands/gal-pipeline/SKILL.template.md#dispatch-mode). Returning to routed execution requires no unresolved host-subagent attempt and a fresh preflight with a new `run_id`. Existing run pins are immutable.

Each task phase uses a two-step host-subagent attempt. Open acquires the prompt and receipt leases, persists snapshots and the immutable manifest, then publishes the started log and `HOST_SUBAGENT_ATTEMPT:` line. The orchestrator spawns one generic host subagent with the materialized spec path, the same phase contract used by an executor, and exact task scope. It must not use `golem-implementer`, `golem-tester`, or `golem-auditor`. The subagent must not commit, push, or edit the execution prompt. Test and audit results go only through the receipt. On return, close validates manifest identity, lease ownership, host session evidence, prompt digest, worktree change, and fresh receipt snapshot before semantic placement and terminal log publication. The orchestrator closes only after receiving the host tool's final result. A timeout does not authorize close. Subagents do not own preflight, task-quality, boundary, convergence, retry, commit, or final verification decisions.

A valid completed host attempt can become dispatch-offload. PASS requires a fresh non-empty regular receipt, a terminal attempt log with `completed`, verified host evidence, and the profile's custody checks. A no-writeback terminal state is not PASS by itself.

A host `implement` attempt that ended in `no-writeback` is accepted only when the committed-task witness holds. Converge-check, the handback checker, and legacy `--close` apply the same witness. It holds only when every condition below is true:

- The attempt log records `attempt_open_head` and `attempt_close_head`, and both name the same full `HEAD` commit. A log without both headers fails, so an attempt that moved `HEAD` never counts as a no-change attempt.
- The task is checked in the execution prompt, and its `Task Final Commit` resolves to a commit that is an ancestor of `HEAD`.
- The worktree is clean. `git status --porcelain --untracked-files=all` shows no change outside `.dev/pipeline/` and the execution prompt.
- An anchor exists. The anchor is either an earlier `completed` `implement` attempt for the task that is dispatch-offload and whose `commit` header, when present, matches the binding, or the engine's verified TEST evidence for the task. When the task requires an audit, the engine anchor also needs a dispatch-offload latest `audit` attempt and a CLEAR audit receipt. When that audit log is v2 or records `receipt_sha256` or `commit`, the receipt must also match the recorded digest and commit binding.

Legacy `--close` decides its exit code from that witness. When a host `implement` close publishes a `no-writeback` log and the witness holds, `--close` exits 0 and prints `gal pipeline: host close passed on the committed-task witness: implement made no change to committed task <task>`. In every other case it exits 1 and prints `gal pipeline: host close recorded no-writeback: <error>`. The close also fails when the prompt or the plan log directory cannot be read, and when an implementation recovery exists or cannot be read.

Two limits apply:

- The witness at close covers only the legacy `--close` path. Guarded execution closes through `resume_host_subagent` in `pipeline_driver.rs`, which does not publish the `no-writeback` log, so a guarded `implement` close still fails. This follows from reading the code. No end-to-end test covers it.
- After a sealed implementation recovery, a later host `no-writeback` attempt makes the recovery read return an error. Every check that reads the recovery then fails closed. Whether that attempt should be accepted instead is an open design question.

The orchestrator records `Verification Independence: DEGRADED_HOST_SUBAGENT`. The finalize-review exception records `Review Independence: DEGRADED_HOST_SUBAGENT`. It does not remove the four-layer review or its evidence requirements. See the [finalize skill](../plugins/gal-core/commands/gal-finalize/SKILL.template.md).

Host-subagent attempts end in one of the terminal statuses below. Each status is written to the attempt log header. Only `completed` can lead to PASS. An `implement` `no-writeback` attempt can still satisfy convergence and handback through the committed-task witness above. Every other status blocks PASS.

| Status | Meaning |
| --- | --- |
| `completed` | Close verified the host session, found the worktree or receipt evidence, and placed the receipt. |
| `no-writeback` | The `implement` phase left the worktree unchanged. The attempt is accepted only through the committed-task witness. |
| `host-session-invalid` | Host session verification failed, or the session had no model evidence while the model policy applied. |
| `model-tier-mismatch` | The host session's model or effort did not match the selected tier. |
| `placement-failed` | Receipt placement did not complete. |
| `lease-owner-mismatch` | The lease owner differs from the attempt's owner. |
| `lease-missing` | The attempt's lease is missing. |
| `identity-mismatch` | The manifest identity does not match the requested attempt. |
| `terminal-replay` | The attempt already has a terminal state, and close was repeated. |
| `abandoned` | The owner authorized recovery after confirming the old subagent stopped and cannot write to the shared receipt. |

`started` marks an attempt in flight. It is not a terminal status.

The orchestrator spawns with the `model=` value on the `HOST_SUBAGENT_ATTEMPT:` line. It passes `--tier` plus `--tier-reason` only for a reasoned manual override. Task content never sets the tier, as described in [Host-Subagent Tier Rules](configuration.md#host-subagent-tier-rules). Host tier configuration accepts any supported model of the host at any tier, so a deep tier may use Sol or Astra. Explicit inherit is treated as degraded. Capability checks are host-specific. Failure is rejected without substitution.

`gal pipeline --phase finalize-review` refuses `--tier` and `--tier-reason`, alone or together and with or without `--dispatch`. It exits 64 before it creates any attempt, lease, or receipt, because the phase fixes the tier of a finalize review.

Legacy execution closes an attempt with `--close` and `--session`. Guarded execution closes it through the existing GAL pipeline prompt's `--require-codex-stop-v1` JSON-action entry using `kind: resume_host_subagent` and the exact binding emitted by the driver after durable checkpoint publication.

Use `--abandon` to recover an unresolved attempt. It may abandon any non-cleanup attempt state, including `started`, `model-tier-mismatch`, and `host-session-invalid`. When the attempt is already `completed` or `abandoned`, `--abandon` performs cleanup only and preserves the terminal state. Cleanup-only recovery never restores or republishes artifacts. It tolerates absent artifacts and validates ownership of artifacts that exist. The command uses a stable OS mutex to serialize inspection and takeover of an existing claim. The lock file remains in place, and takeover occurs only while the mutex is held. A process crash releases the mutex through the OS, so a later invocation can inspect the retained claim. Ownership and artifact checks fail closed. If validation rejects after creating a new claim but before any prompt, log, or artifact write, GAL removes only that new claim. GAL keeps any pre-existing claim. If a write may have partially succeeded, GAL retains the claim for recovery. Legacy `--abandon` always refuses coordinator-owned attempts. The route reads the plan-scoped prompt, the task from `--task`, the phase, and the preflight pin. It never assembles a task specification, so it still works after the prompt lost its task block. When removing the snapshot or spec fails after `--close` published `completed`, `--close` returns a cleanup error and keeps its claim. A later `--abandon` then finishes the cleanup and preserves the `completed` terminal state.

Before `--abandon`, the owner must approve that invocation and confirm from observable evidence that the old subagent has stopped and cannot write to the shared receipt. The same owner message may approve the recovery and continuation through the next `OPEN`; no separate approval is required for `OPEN`. Confirm again from observable evidence before the next `OPEN` that the old subagent has stopped and cannot write to the shared receipt. An `OPEN` PID alone does not prove that the writer stopped. A receipt write observed before stopped-writer confirmation remains part of the old attempt and cannot satisfy the next attempt. The binary checks claim ownership and coordinator state, but it cannot observe human approval or determine whether the old writer has stopped.

If an ordinary host `OPEN` fails before publishing its manifest, `--abandon` can release its retained leases only when the standard task and phase receipt is absent and the ownership evidence matches. Do not pass `--receipt` for this recovery, even if it names the standard path. For unpublished recovery, GAL checks each path component for symbolic links and Windows junctions before releasing either lease. This check also applies to relative paths. GAL preserves the prompt, backup, spec, and other evidence. If lease cleanup only partly succeeds, obtain owner approval for a retry and confirm the old writer remains stopped. A published attempt follows the existing manifest-based recovery path.

| Action | Owner approved recovery and continuation | Observable evidence old writer stopped and cannot write receipt before this action | Result |
| --- | --- | --- | --- |
| `--abandon` | No | No | Refused |
| `--abandon` | Yes | No | Refused |
| `--abandon` | No | Yes | Refused |
| `--abandon` | Yes | Yes | May proceed, subject to ownership and coordinator checks |
| next `OPEN` | No | No | Refused |
| next `OPEN` | Yes | No | Refused |
| next `OPEN` | No | Yes | Refused |
| next `OPEN` | Yes | Yes | May proceed after successful recovery |

Use `--abandon --recover-missing-leases` when a published ordinary host attempt lost its prompt-writer lease, its receipt lease, or both. Without the flag, `--abandon` requires both leases to exist for a non-terminal attempt. The flag changes only that lease requirement. It does not relax the owner approval and stopped-writer confirmation above.

The flag applies only when all of these preconditions hold:

- The attempt is an ordinary host-subagent attempt. GAL refuses an attempt that uses the guarded coordinator profile, and it refuses recovery while a coordinator state exists for the task.
- The requested worktree, task, phase, and host match the manifest identity, and the prompt is the plan-scoped prompt recorded in the manifest.
- The attempt manifest exists. Without a manifest, use the unpublished recovery path above instead.
- The attempt log still reports `started`. Neither the standard receipt nor the recorded receipt exists, no other attempt for the same task is unresolved, and the prompt still matches the attempt snapshot.

GAL refuses these combinations before it changes any lease or artifact:

| Combination | Result |
| --- | --- |
| With `--close`, `--session`, `--dispatch`, or a tier option | Refused |
| With a one-shot route option | Refused |
| With `--fix` | Refused |
| With a raw spec instead of a plan-scoped prompt | Refused |
| With no existing manifest for the attempt | Refused |
| With a coordinator-owned attempt or an existing coordinator state | Refused |
| With `--receipt` | Refused |
| With `--phase finalize-review` | Refused |
| Without `--abandon` | Refused |

When `--close` fails for a correctable reason, such as a rejected session reference, the attempt stays `started` and both leases remain in place. Fix the cause and repeat `--close`, or recover with `--abandon`. Use `--recover-missing-leases` only when a lease is actually missing. After the recovery succeeds, the old attempt is `abandoned`. Run `OPEN` again only afterward, because the recovery order is close or abandon first and then `OPEN` again. Do not run `OPEN` while the old attempt still holds or lacks its leases.

The attempt ID uses only lowercase letters, digits, and underscores, such as `host_<pid>_<nanos>`, because the orchestrator passes it as the Codex `spawn_agent` `task_name`, which accepts no other character. The session reference names the subagent the host tool returned. In Claude Code it is `claude:<agent-id>`. In Codex it is `codex:<agent-path>`, the path `spawn_agent` returns, such as `/root/<task_name>`, or `codex:<rollout-id>`. Close finds the Codex rollout whose `session_meta` names that agent path or rollout ID for the same working directory. A Codex subagent receives its task as an `agent_message` addressed to its own agent path, and close accepts that message as the attempt binding. Close records the rollout ID as `session_id`. When session verification fails, close prints the typed cause, such as `working directory mismatch` or `attempt id absent from user message`, and leaves the attempt `started`.

A host session belongs to the attempt's worktree when its first recorded directory is the worktree root or lies below it. Close finds the nearest ancestor of that directory that holds a `.git` entry, a file or a directory, and that ancestor must be the attempt's worktree. A directory in another repository, in a nested or sibling worktree, or that no longer exists is refused, and so is one with no `.git` ancestor. The working directory mismatch error names both paths, as `working directory mismatch: expected <worktree>, session started in <directory>`. OPEN prints `HOST_SUBAGENT_WORKDIR: <attempt-id> <worktree>` on stderr, the absolute directory the subagent must start in.

The record layouts have separate version rules. The attempt log retains the `GAL-DISPATCH-LOG v1` header and standard dispatch-log fields. Its immutable JSON manifest is an envelope with `state` and `sha256`; the manifest itself has no separate schema-version field. `state` carries `attempt_id`, worktree and prompt paths, task, phase, profile, run ID, host, mode, spec path and digest, receipt/log/snapshot paths, start time, model, effort, tier and source, override reason, policy state, prerequisite refs, failure history, observed model/effort, and prompt/receipt/log/snapshot/worktree digests. The host attempt evidence contract uses v1. Existing v2 validation is unchanged. Vendor transcript and rollout layouts are host-local formats, not stable vendor contracts, so unknown host layouts fail closed.

Guarded coordinator state has its own `schema_version`. Its `host_subagent` identity records checkpoint ID and revision, run ID, attempt ID, optional session reference, and terminal digest. The typed `resume_host_subagent` binding carries checkpoint ID, expected revision, run ID, task, phase, attempt ID, session reference, prompt digest, execution-binding digest, and optional commit. The driver emits the exact binding only after durable checkpoint publication. Legacy close uses `--close` and `--session`. Guarded close uses the existing `--require-codex-stop-v1` JSON action. A malformed, stale, incomplete, or unresolved attempt cannot pass or transition to routed execution.

#### Host Modes

The `host-subagent` dispatch has two host modes, `thin` and `strict`. `gal pipeline-preflight` sets the mode with `--host-mode thin` or `--host-mode strict`, and the receipt records it on a `host_mode:` line. Without the flag, `claude` uses `thin`, and every other host uses `strict`. A receipt without a `host_mode:` line reads as `strict`.

`--host-mode` requires `--dispatch host-subagent`. A resumed run with the same `run_id` cannot change its mode. A different mode needs a new `run_id` and a fresh preflight. `thin` is supported only for `claude`. Preflight never falls back to `strict` on its own.

A direct `gal pipeline <prompt> --phase <phase>` call that opens an attempt follows a `host-subagent` preflight pin without `--dispatch host-subagent`. When the call has no `--dispatch` and no one-shot route option, and the canonical preflight receipt of the prompt pins `host-subagent`, GAL treats the call as `--dispatch host-subagent` and prints `dispatch=host-subagent source=preflight-pin host=<host>` on stderr. It never falls back to a text dispatch. If the host open then fails, it fails as a host open. The call keeps its own behavior for `--close`, `--abandon`, `--recover-missing-leases`, a one-shot route option, a `routed` pin, a missing or unreadable pin, a raw task spec input, and `--phase finalize-review`. `gal pipeline` has no `--host` option because the host comes from the pin, and `--host` exits 64 with `unknown argument '--host'; the host comes from the preflight pin`.

In `thin`, one task dispatches one implement subagent. That subagent implements the task, runs `cargo check -p <crate> --message-format=short` for each changed crate, runs `gal test-run --mode affected --base <Task Base Commit> --head HEAD`, and fixes failures. The `SPAWN` guidance asks for at most three rounds of this loop. GAL does not count or enforce that limit. The subagent does not commit, push, or edit the execution prompt.

Before commit, the working tree has uncommitted edits. `gal test-run --mode affected` therefore records an expected `uncommitted` `scope-gap` and exits non-zero. The subagent judges its self-check by the selected unit results and any other issues. This self-check result is not the task's test verdict.

In `thin`, the orchestrator commits after the implement attempt closes with PASS, and then runs `gal pipeline --phase test`. For each task that is not an exception, that command writes a TEST receipt under `## Test Results`. The receipt carries `Producer: gal-test-entry`, and the command opens no TESTER attempt. The receipt verdict is PASS when the task-level evidence query passes at `Task Final Commit`. When the query fails, or the TEST entry itself fails, the command writes no receipt and exits non-zero.

`thin` writes no criterion results. The `Criterion Evidence` line in converge and handback receipts shows the `test` criteria of these tasks as unverified, and no gate reads that line.

A task is a `thin` exception when one of its criteria has `source_kind` `test` and a Test Plan row Type that is neither `unit` nor `integration`. The comparison is case-sensitive. Unparseable Criteria also count as exceptions. Rows with `source_kind` `orchestrator-check` are never exceptions. An exception task opens a TESTER attempt at `--phase test`.

In `thin`, one implement subagent writes both the tests and the code under test. The TEST entry proves only that the task's tests pass. It does not prove that each criterion has a matching test or that a test checks its `pass_condition`. The task-phase AUDIT, where a task needs one, and finalize review own those two checks.

#### Additional Hosts

`copilot`, `opencode`, and `agy` are open for `host-subagent` dispatch. Each of them runs in `strict` mode and uses the `LegacyInteractive` continuation profile. Each host passed a real-machine inventory on 2026-12-03 with these CLI versions: GitHub Copilot CLI 1.0.119, opencode v2.4.4, and `agy` 1.5.22. On 2026-12-07, the opencode and `agy` record layouts were checked again against the 2026-12-03 inventory files. The Copilot record layout was not checked again on that date.

For these hosts, preflight checks only that the host executable is on `PATH`. For `agy`, it also checks the Antigravity CLI signal. Preflight does not compare CLI versions or read session records. The session record format is checked when the attempt closes.

`--host agy` supports only Antigravity CLI. Preflight accepts it only when the `ANTIGRAVITY_LS_VERSION` environment variable starts with `cli-`. An absent value, or any other value, is rejected. Antigravity App is not supported, because the value it sets was never observed.

Each new host reports its session reference at close. For `copilot`, the reference is the orchestrator session ID from the `COPILOT_AGENT_SESSION_ID` environment variable, written as `copilot:<session-id>`, because subagent events share that session file. For `opencode`, the reference is the child session ID, written as `opencode:ses_...`. For `agy`, the reference is the child conversation UUID, written as `agy:<uuid>`.

At close, session verification for each new host checks the following. The record exists and locates this attempt uniquely. The working directory matches. The session timestamp is not earlier than the attempt start. The session has tool use. The message dispatched to the subagent contains `attempt_id`. The implement attempt used a write tool. When the record has an agent role field, the role must not be orchestrated-only. A record without that field is not rejected for that reason.

New hosts always start the subagent with `inherit`, record the observed model, and set `model_tier_applied: no`. A `hostSubagentModels` entry for a new host is an error.

When a record lacks token fields, the usage record uses `unverified_host_observation`. It never fills in zero or an estimate.

The `--host-session` binding for a new host reports `unavailable`, which is the same result as when no `--host-session` is given. This does not affect whether preflight passes.

### Routed Attempt Abandon

A routed dispatcher that dies can leave its attempt log at `started`, its leases under `.dev/pipeline/.locks/`, and a stale plan-wide operation custody. A later dispatch then refuses to run. Recover with this command:

```text
gal pipeline <prompt> --phase <phase> --task <T-NN> --abandon-routed <pid>-<nanos>
```

The token is the `attempt_id` of the routed attempt. `<pid>` is the dispatcher process ID and must be greater than 0. `<nanos>` is a decimal number. The prompt must be the plan-scoped execution prompt. `--phase` and `--task` are required, and `--workdir <path>` is optional. Never delete or edit files under `.dev/pipeline/.locks/` by hand.

The command runs these steps in order. A failing step leaves every later item untouched:

1. GAL plans the abandon. It reads the attempt log and the leases that the token owns and records their hashes. It changes nothing.
2. GAL takes the operation custody lock and inspects the stale custody. It changes no custody, lease, or log.
3. GAL writes the abandon audit record with `status` `planned`.
4. GAL reclaims the custody. It removes the stale custody only when the `owner` record is unchanged since the inspection.
5. GAL removes the receipt leases and the prompt writer lease, then rewrites the attempt log.
6. GAL sets the audit record `status` to `completed`.

The audit record is written to `.dev/pipeline/<plan-scope>/<T-NN>/routed-recovery/abandon-<token>-<write-time-nanos>-<seq>.json`. It records the token, scope, task, phase, and PID. It also records the raw text and SHA-256 of the custody `owner` record, the attempt log, and every lease that the command removes. The rewritten log keeps its other bytes and changes `terminal_state` from `started` to `abandoned`. It also adds `prior_terminal_state: started` and `routed_recovery_audit: <repo-relative audit path>`.

GAL refuses the command in each case below. A refusal before step 3 writes no audit record and changes no custody, lease, or log. A refusal at step 4 leaves the `planned` audit record, the leases, and the log in place.

- The arguments are invalid. Usage errors exit 64. These include a missing or duplicate token, a missing `--phase` or `--task`, `--phase finalize-review`, an unknown phase, an invalid task ID, a token that is not `<pid>-<nanos>`, an input that is not a plan-scoped prompt, and any other option. That covers `--format-repair-context` and the route options `--executor`, `--model`, and `--effort`.
- The command runs under inherited operation custody.
- `coordinator.json` or `.coordinator-revision-lock` exists in the plan scope.
- The dispatcher process is still running, or GAL cannot determine whether it is running.
- More than one attempt log carries the token as its `attempt_id`.
- The matching log belongs to a host-subagent attempt, or its `task_id` or `phase` does not match. The log `terminal_state` is not `started`, or its `plan_scope` does not match the prompt.
- No started log and no lease of the plan scope belongs to the token.
- A lease is not a regular file, passes through a symbolic link or Windows junction, is not valid UTF-8, or is malformed. GAL also refuses a lease that targets a receipt outside the plan scope, and a receipt lease whose file name does not match its recorded receipt.
- The prompt writer lease names the token, but its `dispatcher_pid` or `start_identity` does not match the token. Its prompt or workdir may also not match the scope.
- A custody without an `owner` record, a malformed `owner` record, and a custody held by a live process or a process that cannot be identified all stay in place and stop the run.
- The audit record cannot be written. The custody, leases, and log then keep their bytes.
- The custody `owner` record changed after the inspection, or a lease or the log changed after planning.
- A process with the dispatcher PID is running again, or its state is unknown, when step 5 starts.

An `abandoned` routed attempt never passes. Converge-check fails closed with `latest attempt '<file>' was abandoned` while it is the latest attempt, so the phase needs a new dispatch. When the prompt writer lease belongs to a different token, the command still succeeds for its own token. It then prints the recovery command for the other token.

### Architectural Overview

GAL can delegate specific pipeline phases to secondary headless coding agent CLIs. Delegation is configured via `executorRouting` in `~/.gal/config/config.json`. For schema definitions, combination registries, and fallback logic, see [configuration.md](configuration.md#executor-routing-executorrouting). This section covers execution mechanics, diagnostics, and recovery.

### Role Roster

| Role | Group | Scope |
| --- | --- | --- |
| `CODER` | pipeline | Implements code changes specified by the active task. Should run on a different model than `TESTER`. |
| `TESTER` | pipeline | Authors and executes tests against public APIs and specifications. Should run on a different model than `CODER`. |
| `AUDITOR` | pipeline | Evaluates performance characteristics and security boundaries. Must run on a model equal to or higher in capability than `CODER`. |
| `ARCHITECT` | planning | Adversarial plan review assessing design trade-offs and latent architectural risk. |
| `ANALYST` | planning | Business-logic analysis verifying domain rules, ROI, and user workflows. |
| `DESIGNER` | planning | User experience, UI styling, and developer tooling review. |
| `RELEASER` | planning | Designs deployment and DevOps flows. Read-only advisory role. |
| `RESEARCHER` | research | Conducts isolated research as one of three parallel workers (`RESEARCHER#0`, `#1`, `#2`). |

The `pipeline` group uses headless CLI dispatch. The `planning` group feeds only the Codex native-agent projection with a `model` and `effort`. It never executes headless dispatch, launches no executor, and ignores `timeoutSecs`, `sshTarget`, and `remoteWorkdir`. The `research` group runs parallel headless workers across up to two configured models.

### Adapter CLI Behaviors

- **opencode**: Dispatches with `--agent build` to provide write permissions, alongside `--auto` for automatic permission approval.
- **GitHub Copilot**: Adds `--no-custom-instructions` and `--disable-builtin-mcps` to stay within prompt token budgets. It also adds one `--disable-mcp-server <name>` for each host MCP server that dispatch resolves from `~/.copilot/mcp-config.json`. Copilot Free requires `model: auto` and runs exclusively in local execution mode.

### Security Warning: Permission Bypass

Headless dispatch uses runtime-specific permission options: `--dangerously-skip-permissions` for Claude Code and Antigravity, `--auto` for opencode, and `--allow-all` for Copilot. These options can grant broad access across the local filesystem and terminal. GAL launches Codex with `--dangerously-bypass-approvals-and-sandbox`, so the Codex child also runs without a sandbox. The Codex Windows sandbox currently fails before it runs any command, as described in [setup.md](setup.md#known-issue-the-codex-windows-sandbox-fails). For Codex mode selection, denial recovery, and rollback, see [setup.md](setup.md#codex-pipeline-execution-setup).

Enable executor routing only on trusted development systems and within secure repositories. Never execute automated routing against untrusted source code or unverified task contracts. While agent prompts instruct models not to run `git commit` or `git push`, operating-system controls do not enforce this instruction.

### Pipeline Execution Order and Evidence

Pipeline attempts serialize write operations to the same canonical prompt using a prompt-writer lease. The orchestrator acquires this lease before reading the prompt snapshot and preparing mutable phase state. Next, it acquires a receipt lease, retaining both leases until receipt placement, terminal evidence collection, and process cleanup are confirmed. Leases are released in reverse order. Independent prompts never share a prompt-writer lease. GAL never reclaims an abandoned lease based solely on lock age. Recovery requires per-invocation owner approval, observable confirmation that the old writer stopped and cannot write to the shared receipt, ownership verification, and authorized cleanup. If cleanup cannot be confirmed, GAL retains all leases and recovery artifacts. Do not manually delete a lock file.

While holding the receipt lease, the attempt captures validated receipt bytes and their digest. Phase writeback consumes this immutable snapshot directly rather than rereading from a released receipt path on disk. Final gate checks verify that on-disk evidence matches this captured snapshot.

Pipeline gates evaluate evidence exclusively from the current attempt. Binary availability, process launch, provider responses, process exit status, receipt validation, and gate outcomes are evaluated as distinct stages. Empty logs, active worker processes, or periods of inactivity do not indicate success or failure. A `PASS` status requires satisfying all three pipeline conditions alongside an independent audit pass. Retries must produce independent evidence; orchestrator approval cannot substitute for a missing audit.

Workflow continuation (via `from <task>`) and executable dispatch (using explicit phase and task arguments) are distinct interfaces. Malformed or stale continuation inputs fail validation before process spawn and never fall back to executing the initial task. Execution bounds, such as stop-at intent, remain strictly in the workflow layer. After a tool yields, the orchestrator waits on the original host session, as specified in `Headless Executor Dispatch` in the `gal-pipeline` skill.

```text
Availability: absent -> Missing; observed denial -> Denied
  incomplete or conflicting lookup -> Unknown; usable candidate -> launch
  -> provider response -> terminal result + current receipt -> smoke result
  [native approval only for an explicitly scoped external comparison]

Outer Codex permission context -> native approval when required
  -> validate input -> prompt-writer lease -> immutable prompt snapshot
  -> receipt lease -> started evidence -> spawn child
       -> child runs without the Codex sandbox
       -> terminal result -> receipt placement -> final evidence
  -> release leases in reverse order after confirmed cleanup
  -> three-condition PASS + independent audit -> next serial phase

Denied request -> truthful failure + recovery point
Unknown cleanup -> retain leases and artifacts; no automatic takeover
Host tool yield -> wait on the original host session
  -> if exit remains unconfirmed: write Interrupted Phase, keep output, do not re-dispatch
```

Offline deterministic tests form the baseline for required pipeline verification. Optional live integration checks require explicit opt-in within a preauthorized, disposable environment. Developer acceptance testing—covering Desktop mode selection, user login, and live environment behavior—is tracked as distinct evidence. Omitted manual or live checks are marked **NOT RUN** rather than `PASS`, and do not block pipeline execution or finalization. Follow the [Codex setup checklist](setup.md#developer-acceptance-checklist) when performing these checks.

### Remote Dispatch (SSH Lane)

Remote execution is configured directly within `executorRouting` rather than via dedicated commands. The `/gal pipeline` workflow behaves identically whether workers run locally or across remote SSH sessions.

**Host prerequisites** (must be provisioned manually before dispatch):

- Target systems must support non-interactive SSH authentication (`BatchMode=yes`). Interactive password or passphrase prompts are treated as connection failures.
- Target coding CLIs (`claude`, `codex`, `agy`, `opencode`) must be installed and logged in on the remote machine. The `gal` binary is not required on remote hosts.
- Before dispatch, the remote checkout designated in `remoteWorkdir` must match the local Git `HEAD` commit and have a clean working tree.

**Execution flow**: Remote dispatches execute synchronously across an SSH session. After a modifying task completes successfully, GAL retrieves uncommitted remote changes and applies them to the local control repository. Only after local changes apply cleanly does GAL reset the remote repository (`git reset --hard && git clean -fd`). If applying local changes fails, the remote repository is left untouched for troubleshooting.

The `remoteWorkdir` setting must point to a **dedicated GAL checkout**. Never point this path to an interactive working checkout, as post-task cleanup permanently discards uncommitted files.

**Operational limitations**: Copilot does not support remote SSH execution due to CLI parameter limitations, and attempting remote Copilot dispatch returns an error. Windows remote hosts are unsupported because execution depends on POSIX shell environments. SSH connections do not support automatic reconnects or mid-task resume. If an SSH session drops, the task fails immediately. Remote execution runs single tasks sequentially: because the local control repository advances its `HEAD` commit after each task, remote checkouts must be synchronized before subsequent remote dispatches can run.

### Worker Isolation Boundaries

When `/gal pipeline` dispatches a task to a headless executor, the secondary agent functions as an execution worker rather than a workflow orchestrator. To prevent secondary agents from misinterpreting repository instructions (such as workflow obedience markers) as directives to run pipeline commands, GAL enforces role isolation:

1. **Task specification scoping**: Rendered task specifications embed a `## Dispatched Worker Boundary` block above `## Task Goal`. This section restricts the agent to its specific task assignment. It strictly forbids executing `gal` subcommands (including `gal pipeline-preflight`, `gal pipeline-handback-check`, `gal boundary-check`, and `gal pipeline`) because orchestrator gates are managed centrally. It also forbids loading workflow skills. Dispatched workers must follow only their designated task goals, file allowlists, and inline `## Agent Contract`.
2. **Instruction suppression**: Secondary CLIs often auto-load repository instruction files (`AGENTS.md` or `CLAUDE.md`) into system prompts. Where supported, GAL passes flags to suppress repository-level instructions, ensuring only the self-contained task specification guides the model.

| Executor | Repository Instructions | Suppression Mechanism | Verified Version | Behavior |
| --- | --- | --- | --- | --- |
| **codex** | Exposed (`AGENTS.md`) | `-c project_doc_max_bytes=0` | codex-cli 0.149.1 | Passes `-c project_doc_max_bytes=0` to suppress local `AGENTS.md`. User-level `~/.codex/AGENTS.md` remains active. |
| **copilot** | Exposed | `--no-custom-instructions`, `--disable-builtin-mcps`, `--disable-mcp-server <name>` | Copilot CLI | Disables repository instructions, built-in MCPs, and each resolved host MCP server to maintain self-contained prompt context. |
| **claude** | Exposed (`CLAUDE.md`) | `--setting-sources user` | Claude Code 2.1.251 | Passes `--setting-sources user` to ignore local `CLAUDE.md` and repository configs while preserving user settings. |
| **opencode** | Inconclusive | None | opencode 1.18.25 | Discovery timed out during testing, so no suppression flags were applied. Treat isolation status as unverified. |

## Dispatch Logging and Diagnostics

Each dispatch generates two persistent operational records per task.

### Layer 1: GAL Executor Logs

Executor logs provide a standardized audit trail across all supported tools. Logs are stored under `.dev/pipeline/<plan-slug>/<task>/` (or `.dev/pipeline/<yyyymmdd>/test-direct/` for manual dispatches) using the naming pattern `<timestamp>-<attempt>-<task>-<phase>-<executor>.log`. The file header records terminal status, exit codes, resolved model names, Git commit hashes, and provider session identifiers. The `---STDOUT---` section captures full provider event streams: messages, shell executions, file edits, and token usage. Always consult these logs when evaluating agent actions.

Log headers classify runs into standard terminal statuses:

| Status | Description |
| --- | --- |
| `completed` | Process exited with code 0, receipt was confirmed, and worktree modifications matched expectations. |
| `no-receipt` | Process exited with code 0, but the expected receipt file was missing, empty, or unreadable. |
| `workdir-escape` | Legacy status retained for historical log analysis, not emitted by current dispatchers. |
| `no-writeback` | Process exited with code 0 and returned a receipt, but the working directory contained zero modifications. |
| `timeout` | Process was terminated for exceeding the configured timeout threshold. |
| `timeout-no-output` | Process timed out before emitting output. |
| `timeout-midrun` | Process timed out after emitting partial output. |
| `disconnected-partial` | Process exited with a non-zero exit code. |
| `unavailable` | The requested executor CLI was not found on system `PATH`. |

This table lists the terminal statuses of executor dispatches. Host-subagent attempts write the same log header and use their own terminal statuses: `completed`, `no-writeback`, `host-session-invalid`, `lease-owner-mismatch`, `lease-missing`, `identity-mismatch`, `terminal-replay`, `placement-failed`, and `model-tier-mismatch`. Note that `started` represents an in-flight execution marker rather than a terminal status.

The `no-writeback` status adheres to specific operational boundaries:

- **Phase scope**: Applies strictly to the `implement` phase. It does not apply to `audit` or `test` phases, which write results to receipts in `.dev/pipeline/` rather than modifying tracked repository files.
- **Content hashing**: If files retain identical `git status --porcelain` markers before and after execution (such as pre-modified files), change detection compares SHA-256 content hashes to avoid misclassifying real edits as `no-writeback`.
- **Ignored paths**: If all modifications fall within gitignored paths, execution is reported as `no-writeback` because working tree monitors track version-controlled files only.
- **Contract coupling**: Status classification depends on the phase delivery contract: `implement` delivers changes via tracked files, whereas `audit` and `test` deliver changes via receipts.

### Tracking `contract` and `contract_source` Metadata

Prompt-driven dispatches include `contract=<path> contract_source=workdir|ancestor|exe-side|embedded` within `Dispatch:` log markers and header sections. These fields identify the exact agent contract executed by the worker:

- `workdir` / `ancestor`: Contract loaded from a local GAL checkout.
- `exe-side`: Contract loaded from files adjacent to the active `gal` binary.
- `embedded`: Contract extracted from embedded defaults at `~/.gal/embedded-src`.

Raw `gal dispatch` executions and direct task-spec dispatches omit these metadata tags because they do not evaluate provenance hierarchies.

### Reasoning Effort Metadata (`effort`)

Dispatches with provenance tracking append an `effort=<value|(default)>` parameter to log headers. This value is resolved during initial route selection and remains constant throughout the task. Unrouted dispatches omit this parameter to maintain backwards-compatible log formats. When routing generates an `OFFLOAD` directive, `gal dispatch-script` renders a standard reporting line (`Dispatched: <phase> <T-NN> - <ROLE> as <executor>, model <model>, effort <effort>`) for orchestrator output.

### Layer 2: Native Session Resume

Log headers record the provider's `session_id`, allowing operators to resume sessions in native CLI interfaces:

| Executor | Native Resume Command | Default Visibility |
| --- | --- | --- |
| **claude** | `claude --resume <session_id>` | Visible in session history. |
| **codex** | `codex resume <uuid>` | Hidden by default. Use `--include-non-interactive` to display in menus, or `--all` to ignore directory filters. |
| **opencode** | `opencode run -s <session_id>` (or `opencode export <session_id>`) | Visible in session history (`opencode session list`). |
| **copilot** | `copilot --resume=<session_id>` | Stored in `~/.copilot/session-store.db`. Resumable by ID, with no listing command. |
| **agy** | `agy --conversation <uuid>` | Stored in `~/.gemini/antigravity-cli/brain/<uuid>/`. Browsable by ID only. |

Consult Layer 1 executor logs for automated verification evidence. Use Layer 2 commands when manual intervention in native runtime environments is needed.

### Executor Smoke Tests (`gal doctor --executor-smoke`)

The `gal doctor --executor-smoke` command validates headless dispatch workflows across `codex`, `claude`, `copilot`, `agy`, and `opencode`. It uses isolated test routing configurations to dispatch a minimal verification task that writes a single receipt line. Results are recorded in `.dev/pipeline/<yyyymmdd>/test-executor-smoke-<HHMMSS>Z/local/` containing JSON summaries, readable status tables, and raw logs.

| Status Code | Description |
| --- | --- |
| `PASS` | Dispatch succeeded, and the receipt was verified. |
| `NOT_INSTALLED` | The lookup proved that the CLI is absent from the execution context. A lookup that is denied or inconclusive is never reported as not installed. Install the CLI and make sure it is on `PATH`. |
| `NOT_AUTHENTICATED` | The CLI is not logged in. Run the tool's login command. |
| `ACCESS_DENIED` | Access to the executor launch path was denied. The provider is not started. Check the executable permissions and the relevant policy. |
| `AVAILABILITY_UNKNOWN` | The executor launch path could not be resolved. The provider is not started. Check the configured executable path. |
| `AUTH_UNKNOWN` | Authentication status could not be pre-verified. Executes a test task to determine status. |
| `UNSUPPORTED` | The specified executor name is not one of the five supported tools. |
| `CONFIG_ERROR` | Configuration validation failed before dispatch (e.g., unsafe `--report-dir`). |
| `CALL_FAILED` | Executor exited with a non-zero exit code. Check the executor log. |
| `NO_RECEIPT` | Process exited with code 0 but generated no receipt file. |
| `TIMEOUT` | Execution exceeded the timeout limit. Adjust `--timeout` if models respond slowly. |

Remote smoke tests use `--transport ssh --ssh-target <target> --remote-workdir <dedicated checkout>`. Host accessibility and login checks execute directly **on the remote machine**. Reports are written to `.dev/pipeline/<yyyymmdd>/test-executor-smoke-<HHMMSS>Z/ssh/`. The `--remote-workdir` directory must point to a dedicated checkout synchronized with the control repository's Git `HEAD`.

| Remote Status Code | Description | Recommended Action |
| --- | --- | --- |
| `SSH_UNREACHABLE` | Non-interactive SSH connection could not be established. | Check host network reachability and SSH key authentication. |
| `REMOTE_GUARD_FAILED` | Remote checkout is missing, dirty, or out of sync with control `HEAD`. | Resync the dedicated remote checkout to match local `HEAD` and clean untracked files. |
| `REMOTE_FETCH_FAILED` | Remote command completed, but receipt retrieval failed. | Inspect executor logs and remote receipt paths. |

Remote Copilot returns `UNSUPPORTED` due to remote transport limitations. Passing smoke tests requires both clean process completion **and** retrieval of valid, non-empty receipt files.

Without `--strict`, a smoke run that completes exits with code 0 whatever each row's status is. With `--strict`, any status other than `PASS` exits with code 1. A configuration error exits with code 1 before dispatch. Examples are an unsupported `--transport`, or an `ssh` transport without both `--ssh-target` and `--remote-workdir`. Diagnostic tables and JSON logs serve as the definitive source of test results.

## Usage Reports and Assessments

Use these commands to inspect usage after a run. The contract is [`usage-accounting.md`](../plugins/gal-core/conventions/usage-accounting.md).

```text
gal usage collect --run <run-id> [--binding <path>] [--rates <path>]
gal usage report --run <run-id> [--snapshot <snapshot-id>] [--assessment <assessment-id>] [--json]
gal usage assess --run <run-id> --snapshot <snapshot-id> --input <path>
```

### Collect and Report a Run

1. Run `gal usage collect --run <run-id>`. When preflight recorded the orchestrator binding through `--host-session`, no binding file is needed. Otherwise, pass the binding file for the run with `--binding`. Add `--rates` only when you have an owner-supplied rate set.
2. Run `gal usage report --run <run-id>` to read the report. Without `--snapshot`, the report uses the latest valid factual snapshot and only the latest assessment that names it.
3. Add `--json` when a tool needs the report. The JSON document is the only output on stdout. Diagnostics go to stderr.
4. Run `gal usage collect` again after the final turn becomes observable. The new collection creates a new snapshot. The earlier snapshot does not change.

The text and JSON reports both carry an orchestrator entry. It names the bound host session, or it states why the orchestrator is unavailable. A standalone `gal dispatch` records its usage under the run ID `standalone-<attempt-id>` and prints that run ID on stderr.

Reports never collect evidence and never refresh quota. A report with partial or unavailable accounting exits with code 0. An invalid selection exits with code 64. A storage or integrity failure exits nonzero. Dispatch exit codes never change to show accounting coverage.

### Failed and Resumed Attempts

A failed attempt keeps its usage. A resume creates a new attempt. The task total sums the known usage of every attempt.

| Attempt | Outcome | Units |
| --- | --- | --- |
| 1 | Failed | 100 |
| 2 (resume) | Succeeded | 60 |
| Task total | | 160 |

Each attempt keeps its own outcome decision. The total does not change the outcome of either attempt.

### Inclusive Parent Totals

A parent session can report a total that includes its child. The report counts the child once. In the reconciliation fixture, the parent reports 200 output units, and the child reports 60 units inside that total. The task total is 200. A total of 260 would count the child twice.

### Unknown Cost

When the rate set has no rate for the observed model, billing mode, and unit, the estimate is unknown. The report keeps the reason and does not show zero. The provider-reported amount and any confirmed charge are shown separately, and they are never added to the estimate.

The following state is an example. The exact label text depends on the report.

```text
estimate: unknown (no rate for provider codex, model gpt-x, billing mode standard, unit per_million_tokens)
```

### Quota Report Examples

Quota rows appear in the account-capacity section. They never add to the task total. The examples below show how the report marks each state. The reason text and timestamps come from the report tests, and the layout is abbreviated.

| Case | What the report shows |
| --- | --- |
| Missing window | The window reads as unknown with its reason, for example `provider sent no five-hour window`. The report never reads a missing window as zero or unlimited. |
| Shared-account reference | Two attempts that return the same quota reference show it once, with both attempts linked. The reference is not a cost in either attempt. |
| Stale or unknown time | A missing provider observation time reads `observed_at_unix_ms: not recorded`, with the collection time shown separately, for example `collected_at_unix_ms: 1800000200000`. Freshness stays unknown. |
| Unsupported source | The row shows the provider identity and the recorded gap. For GitHub Copilot CLI, the gap is pinned to the tested CLI 1.0.98. |

A failed refresh keeps the previous values. The record shows the acquisition status as failed and keeps the original observation time. A historical report uses the stored references and never queries current quota.

### Retrospective Assessment

An assessment classifies contributions in an existing snapshot. It never changes the snapshot. The input is a JSON object with exactly these fields: `useful_work_rule`, `author`, `session_id`, `model`, `supersedes`, `assignments`, and `residuals`. The CLI binds the snapshot and its digest.

```json
{
  "useful_work_rule": "accepted when the run kept the change, support when it informed the kept change",
  "author": "orchestrator",
  "session_id": "review-session-1",
  "model": "claude-haiku-5-5",
  "supersedes": null,
  "assignments": [
    {
      "contribution_id": "obs-child/output",
      "outcome": "accepted",
      "reason": "the child attempt produced the kept change",
      "evidence": ["child-session-diff"]
    }
  ],
  "residuals": [
    {
      "parent_contribution_id": "obs-parent/output",
      "covered_contribution_ids": ["obs-child/output"],
      "outcome": "support",
      "reason": "the parent's own turns explored the change",
      "evidence": ["parent-session-log"]
    }
  ]
}
```

```text
gal usage assess --run run-a --snapshot snap-a --input assessment.json
```

- An input that contains a price, a token count, a total, a quota field, or any other field fails with exit code 64.
- An explicit assessment that names a different snapshot fails with a mismatch diagnostic.
- The parent residual covers the child contribution. It does not add the child's units again.

## Workflow Recovery

### Resolving Finalize Gate Failures

Run `gal finalize-check` and inspect all output lines. In complete verification runs, checks execute in fixed order: `authoritative-command`, `naming-gate`, `sync-idempotency`, `finalize-mode`, `project-source-doc-existence`, `project-md-bound`, `state-bound`, `contract-roster-parity`, `doc-link-resolution`, and `working-tree-clean`. Repositories with a root `plugins/gal-core/` directory evaluate ten checks. Repositories without it evaluate eight, omitting `contract-roster-parity` and `doc-link-resolution`. `pass` and `advisory` are non-blocking receipt states. `fail` and `not-run` block. Full-mode finalize failures follow their owner route and stop. The only formatting recovery in finalize applies to a fresh, bound `hygiene-only` receipt when every failed or not-run row is eligible `format`. It shares the invocation's two-round budget and requires a fresh verified rerun. The bounded-index hygiene rules, including finding classes and repair limits, are defined in [`.dev` finding handling](../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity).

The `sync-idempotency` check verifies that candidate adapter renderings remain deterministic across multiple passes and does not write changes to disk. Differences between projected files and disk state are reported as drift and do not fail this gate.

The `authoritative-command` check reports execution exit codes and process errors. The `working-tree-clean` check reports uncommitted file counts and status output. Other checks report concise summary statuses.

Hygiene verification evaluates eight checks: `project-source-doc-existence`, `state-bound`, `project-md-bound`, `durable-layer-commit`, `finalize-review-shape`, `contract-roster-parity`, `doc-link-resolution`, and `working-tree-clean`. Repositories without a root `plugins/gal-core/` directory evaluate six, omitting `contract-roster-parity` and `doc-link-resolution`. This confirms clean repository state and valid `### Finalize Review <date>` structures before plan files are removed. Bounded-index findings from `project-source-doc-existence`, `state-bound`, and `project-md-bound` are `advisory` and do not block a receipt. GAL normalizes and repairs `.dev/project.md` and `.dev/state.md` before the applicable gate, then reruns the check once. If a finding remains, it records or updates one `Hygiene debt:` row in `.dev/state.md`, keyed by the running plan slug, and includes it in handback and finalize reports. A successful recheck removes that row. `fail`, `not-run`, and missing evidence remain blocking. See the canonical [finding and repair rules](../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity).

Each gate run that tests a new HEAD with a non-empty selection is one test round. The round ledger is `gal/finalize-rounds/<plan-scope-key>.json` under the Git common directory, and scoped mode and whole-suite mode share it. A restart, `gal pipeline-clean`, deleting `.dev/pipeline/`, or removing the worktree does not reset the round count. A run that is stopped before its tests end adds no round. Before the first unit, the gate writes `<ledger file name>.started` beside the ledger, with the round number, the HEAD, the start time, the process id, and the number of selected units. A run that ends removes that file. When the next gate finds it, the receipt gets an advisory `finalize-round-interrupted` row that states those values. A new HEAD with an empty selection adds no round.

Plans that one branch carries together are its members. A member is the target plan and every other `.dev/plans/*.prompt.md` in the HEAD tree that the branch changed and that differs from the integration branch tip. Git decides the members, and no plan declares them. With two or more members, they share one ledger `gal/finalize-rounds/shared/<hex>.json` and one three-round limit. Round 1 selects the union of the branch diff and the `Acceptance` commands of every member, and the shared ledger keeps the review of each member apart. A branch with one plan keeps `gal/finalize-rounds/<plan-scope-key>.json`. Once the branch has two or more members, the ledger `<scope>.json` of any member stops the gate with `BLOCKER finalize-rounds-ledger-invalid`, whichever gal version wrote it. A gal before 0.3.7 wrote such a ledger for every plan. A shared ledger whose plan list differs from the current members and names at least one of them stops the gate the same way. The owner deletes the named ledger. One broken shared ledger blocks the gate of every plan in the repository until the owner deletes it.

The finalize review of each member excludes the commits of the other members, which its review spec lists on the `Excluded member commits:` line. When the commits of a member reach the integration branch without a merge, for example by cherry-pick or as one combined commit, the merge base stays the same, so a stale exclusion list can be accepted. A cross merge of a commit that is not a note is not detected as interleaved history, but both members review that commit.

- Round 1 selects tests as described under [Finalization](#finalization-artifact-persistence-and-cleanup).
- Round 2 and round 3 select only the failures of the previous round plus the tests that the fix diff affects. They never switch to the whole suite, and `GAL_FINALIZE_FULL_SUITE` has no effect. When the engine cannot decide which tests a changed trait method affects, the round runs the candidate tests, and the receipt and the ledger record why. When the impact covers every unit, both state why.
- A previously failed case that the fix deleted fails the round. A previous issue without a test unit stays a failure while the engine still reports it.
- On the same HEAD with the same toolchain identity and whole-suite request, the gate replays the recorded test results. It launches no test unit and adds no round. Non-test commands run again.
- On the same HEAD, a changed toolchain identity reruns the last round in place. Setting `GAL_FINALIZE_FULL_SUITE=1` when the last round is round 1 and did not request it also reruns that round in place. No other change of the variable reruns a round. Earlier failures that a rerun does not select stay in the round.
- When the last round ran at the gate HEAD, the integration merge step updates that round in place and records the merged HEAD. When the gate recorded no round and the merge selection is not empty, the step opens a round under the same limit. A repeated merge step with the same gate HEAD and merged HEAD replays its result.

Three blockers stop the run before any test unit starts, and finalize stops for human intervention:

- `BLOCKER finalize-rounds-ledger-invalid`: the ledger cannot be read or parsed, or the HEAD of its last round is not an ancestor of the current HEAD, for example after an amend. The gate does not restart from round 1. Merging the integration branch keeps the earlier HEAD an ancestor.
- `BLOCKER finalize-rounds-exhausted`: the ledger holds three rounds and a fourth is needed, because round 3 still has failures or a new HEAD has a non-empty selection. Rounds that passed also count. On the same HEAD with failures in round 3, the gate reports this blocker instead of a replay, unless the toolchain identity changed. The message lists the remaining failures, or states that none remain, and gives the ledger path.
- `BLOCKER finalize-multi-plan-invalid`: the branch has two or more plans, counting a prompt that the checks refuse as a member, and one of them cannot be finalized together with the others. The causes are an unchecked task, a prompt that cannot be read or gives no scope key, two prompts that derive the same scope key, another integration branch, no checked task line with a note, a note commit that does not resolve or is not an ancestor of HEAD, a git command that fails during the checks, and interleaved history. History is interleaved when an open note commit of one member, one that the integration branch tip cannot reach, equals or is an ancestor of a note commit of another member. The message names the plans and states the fix. For interleaved history, merge one plan into the integration branch first, then merge the integration branch into the feature branch. A new plan prompt that the branch creates also becomes a member, and its unchecked tasks stop the gate. A branch with one plan stops when it changes a prompt that gives no scope key. The selection reads the `Acceptance` of every member, so a member with an unreadable prompt blocks the gate of every member. An `Acceptance` parse error reaches the gate as `BLOCKER finalize-test-selection-unavailable` that names the plan.

For the two ledger blockers, human intervention means that the owner deletes the ledger file named in the message, and the next run starts at round 1. An agent must not delete the round ledger.

`BLOCKER finalize-landing-stale` comes from the landing-ready check before the merge into the integration branch, not from the gate. [Finalization](#finalization-artifact-persistence-and-cleanup) describes that check.

Troubleshoot gate failures by category:

- Authoritative command errors, environment faults, or uncommitted files require independent remediation. Do not attempt ad-hoc fixes during finalization.
- If unmerged paths include `.dev/state.md` and other files, `gal state-merge` may resolve supported disjoint state places while leaving every other unmerged path untouched. Conflicts in authority-bearing files, unsupported state places, or conflicts in other paths remain integrity stops. The canonical rules define finding classes and report details.
- Empty or invalid rows in `### Finalize Review <date>` fail `finalize-review-shape`. Re-run reviews to generate valid table entries before rechecking hygiene.
- If uncompleted tasks remain while the plan status is not `DONE`, return to `/gal pipeline` to complete the remaining tasks.
- If a plan is marked `DONE` while unverified or contradictory state remains, treat this as state corruption. Stop immediately and document findings in handoff notes.

Failed finalize gates never permit automatic overrides or manual tampering with receipts.

Terminal recovery runs only after committed states are confirmed clean:

1. Run `gal pipeline-preflight --terminal-reverify <prompt-path>`.
2. Once verified, the ORCHESTRATOR executes goal-backward verification in the current process.
3. Run `gal pipeline-handback-check <prompt-path>`.
4. Run `gal finalize-check <prompt-path>`.

### Worktree-Local Runtime Handoff

The `stable PATH shim` is the `package-manager` entry point. It resolves the worktree root from the directory where the command starts and hands off to that root's executable before trusting runtime state. The root is the nearest ancestor that is a GAL source checkout, else the git top-level directory, else the start directory. A command started in any subdirectory therefore uses the same binding as a command started at the root. Start each command inside a worktree of the repository. A directory that is no GAL source checkout and no git worktree has no root of its own, so the root falls back to that start directory, and the command binds that directory instead of a repository root. The resolved executable root is explicit. An `explicit-root` is the only place a source acceptance run may write. A coordinator binding is the durable authority for guarded execution, and an untrusted or missing binding stops the operation. Bindings and receipts record paths in one normalized form, without the Windows verbatim prefix `\\?\` and with `/` separators.

When a worktree has no valid binding, the shim returns a handback with `execution_binding_sha256`, the digest that a handback or receipt carries. The coordinator validates the handback and the explicit executable root before it performs a `safe rebind` of the worktree. A `safe rebind` is rejected while an attempt is active, a checkpoint is unconsumed, or a projection is pending. A successful rebind publishes a new immutable generation and retains the prior generation and its evidence.

Before accepting a gate receipt, verify its digest against both the stored checkpoint and the current binding. If either digest differs, stop and resolve the binding before continuing. Do not reinstall GAL or delete shared installation state to recover a worktree.

The shared shim changes only through a package-manager release. Source updates use immutable generations and safe rebinds without replacing the shared shim.

Trust a gate receipt only after `gal doctor --verify-receipt <receipt> --expect-scope <standalone|coordinator:<plan-scope>>` passes through the bound executable. If the receipt digest does not match the stored checkpoint and current binding, stop. Do not trust the receipt or rerun the gate.

Pipeline evidence commands derive the `binding_scope` of their runtime receipt from the plan's `coordinator.json`. When that file is missing, GAL reads it from the success handoff of the retired run. If a newer run generation exists at the same scope, that read is refused as superseded. Only the runtime receipt identity treats this refusal as no coordinator and falls back to the `standalone` binding. GAL recognizes the refusal by its error type, not by its message text. Any other read failure, such as a corrupt evidence ZIP, stops with `coordinator unreadable`. Every other reader of a scope file treats the superseded refusal as an error.

```text
stable shim -> explicit executable root -> coordinator binding
     |                                  |
     +-> digest handback -> validate ---+
                                   | valid
                                   v
                           safe rebind -> immutable generation
                                   | unsafe
                                   v
                               hard stop
gate receipt -> checkpoint digest + binding digest -> accept or stop
```

### Clearing Receipt Leases

Receipt leases prevent concurrent dispatches from overwriting deterministic receipt files. Messages such as `reason=receipt-preparation-failed` or `reason=remote-receipt-freshness-failed` indicate active or orphaned lock files. They do not grant permission to delete receipt directories indiscriminately.

Inspect stderr for the specific lock path: `.dev/pipeline/.locks/<hash>.lock` (or `.dev/pipeline/.locks/<hash>.lockdir` for remote runs). Before clearing locks, ensure that associated local or SSH processes are no longer executing. Once verified, delete only the specific lock file or the remote `owner` file within its lock directory. **Never delete the entire `.locks/` folder.**

Receipt failure codes:

| Failure Code | Description |
| --- | --- |
| `remote-receipt-fetch-failed` | Target receipt is missing, empty, a symlink, or unreadable. |
| `remote-receipt-fetch-timeout` | Receipt download exceeded the network timeout limit. |
| `remote-receipt-fetch-read-failed` | Pipe read failure resulted in incomplete stdout capture. |
| `remote-receipt-fetch-too-large` | Receipt output exceeded the 1 MiB size limit. |
| `receipt-lease-cleanup-failed` | Local lock file could not be removed during normal cleanup paths. |
| `remote-receipt-lease-cleanup-failed` | Remote owner lock could not be cleared, so locks fail closed for safety. |
| `remote-receipt-lease-cleanup-timeout` | Remote owner lock cleanup exceeded its timeout after the helper SSH process exit was confirmed. |
| `remote-receipt-lease-cleanup-timeout-unconfirmed` | Remote owner lock cleanup exceeded its timeout, and the helper SSH process exit was not confirmed. |
| `remote-receipt-lease-cleanup-failed-unconfirmed` | Remote owner lock cleanup failed, and the helper SSH process exit was not confirmed. |
| `remote-receipt-fetch-timeout-unconfirmed` | Receipt download timed out, and the helper SSH process exit was not confirmed. |
| `remote-receipt-fetch-failed-unconfirmed` | Receipt download failed, and the helper SSH process exit was not confirmed. |
| `remote-receipt-freshness-failed` | The remote receipt did not pass the freshness check. |

Codes ending in `-unconfirmed` indicate that local helper SSH processes exited without confirmation. Exit code 73 indicates a normal process return code rather than a lease failure unless accompanied by specific freshness sentinels.

### Handling Semantic Write-Back Failures

For prompt-driven dispatches (`audit` or `test`), an exit code of 0 indicates that a receipt was delivered to `<task>-<phase>.receipt.md`. It does not mean the task is complete or that prompt files were updated. Updating prompt content is managed exclusively by the `gal` control node, which validates payloads against a fail-closed semantic write-back gate.

Pipeline-bound test and audit receipts must start on their first line with `### [T-NN] YYYY-MM-DD`. The executor must put no metadata or other preamble before that heading. The control node rejects a metadata-first receipt without changing the execution prompt. A valid test receipt is placed under `## Test Results`, and a valid audit receipt is placed under `## Review Results`.

The validator recognizes field lines after leading whitespace and an optional `- ` prefix. A field can use `Key:`, `**Key:**`, or `**Key**:`; key names are case-insensitive and must match exactly. A TEST receipt must contain exactly one `Verdict` field. `PASS` may pass, while `FAIL`, `BLOCKED`, a missing or duplicate field, or any other value fails. An AUDIT receipt must contain exactly one `<!-- AUDIT_REVIEW: CLEAR -->` or `<!-- AUDIT_REVIEW: FINDINGS-OPEN -->` marker. Only `CLEAR` may pass. Prose such as `blocking`, `reject`, or `approve` does not determine the AUDIT verdict.

TESTER red-proof tests and their isolated checkout belong in `.dev/pipeline/<plan-slug>/<task>/red-proof/`. Receipt test paths must point to that directory.

At the end of TEST or AUDIT, the dispatcher compares the workdir change sets before and after the phase, excluding `.dev/pipeline/` and an in-workdir execution prompt. Any change, or an unavailable fingerprint, ends the phase as `workdir-changed`; the phase cannot pass. In `legacy_interactive` mode, the orchestrator can use one 2d boundary repair round to restore the listed paths to `HEAD`, then redispatch the same phase once. Host-subagent and guarded modes have no repair round and require a `Human Handback — boundary-scope-decision`.

The implement dispatch records `workdir_dirty_at_dispatch` in its attempt log. Its value is `[]` when the workdir is clean, a JSON array of changed paths otherwise, `truncated` when the value exceeds the size limit, or `unavailable` when the snapshot is missing. A 2d boundary repair is eligible only when every out-of-allowlist path is absent from the recorded list and the value is neither `truncated` nor `unavailable`.

**Failure symptoms**: If validation fails, `gal` prints `phase-writeback semantic failure for task <T-NN>` to stderr, logs error details to the pipeline log, and exits with a non-zero code. The on-disk execution prompt remains unmodified, preserving prompt immutability.

Operational scope:

- Receipts from local and SSH dispatch paths pass through the same semantic gate, ensuring consistent prompt updates.
- Raw specifications (`PipelineInput::RawSpec`) and direct dispatches (`gal dispatch`) bypass write-back gates because they operate without authoritative prompt files.

Troubleshooting write-back errors:

- **Outdated agent contracts**: If an executor outputs malformed Markdown (such as missing verdict markers or stray headings) or attempts to edit prompt files directly, run `gal refresh` to resynchronize projected contracts.
- **Malformed receipt structures**: Check receipt files in `.dev/pipeline/<plan-slug>/...` or consult the pipeline log for syntax issues, such as missing `### [T-NN] YYYY-MM-DD` headers or mismatched task identifiers.
- **Rerunning tasks**: After addressing contract or formatting errors with `gal refresh`, rerun `/gal pipeline`. Never paste Markdown snippets into execution prompts manually. Automated placement ensures content is inserted under the proper `## Test Results` or `## Review Results` headings.

## Verification and Review Contracts

The source contracts define workflow behavior. This guide summarizes the current requirements and links readers to those contracts.

### Pipeline decisions and precedence

Handback decisions are `continue`, `goal-verified`, `human-required`, `retry-ceiling`, `stop-at`, `design-defect`, `format-repair`, and `gal-defect`. Evidence is validated before classification. Existing safety, Protected Path, high/critical, and boundary-scope stops take precedence. A design-defect stop follows those checks and precedes the existing retry-ceiling, stop-at, and remaining classifications. A terminal decision carries `continue_action: none` and does not authorize dispatch or finalize. A `format-repair:<phase>` stop yields `format-repair`. A `format-repair-exhausted:<phase>` or `executor-failure:<phase>` stop yields `gal-defect`. Both decisions override only an unauthorized `continue`.

### Verification Impact and Map

Every task declares exactly four Boolean flags in its Verification Impact object: `contract_docs`, `code_logic`, `cli_surface`, and `cross_boundary`. At least one flag must be true. The required layers are the union of the enabled flags: `contract_docs` requires `contract-doc`, `code_logic` requires `unit`, `cli_surface` requires `cli`, and `cross_boundary` requires `integration`. A map may include additional valid layers. Reviewers assess whether the flags truthfully describe the task. Parsers validate syntax and coverage.

The Verification Map has six columns: Task, Layer, Proof Command, Expected, Producer, and Evidence. Each task needs at least one valid row for every required layer. Rows must use known task IDs and layers, contain nonempty cells and commands, and avoid duplicate task/layer pairs. Preflight and prompt checks treat Proof Command as text and never execute it.

A pipe inside a Map cell belongs to the cell only when an odd number of consecutive backslashes precedes it, as in `\|`. An even count, including zero, ends the cell. GAL removes only the outer border pipes and the outer whitespace of each cell and keeps every other byte, so the backslash stays in the cell. A cell is never unescaped, merged, or skipped when empty. An extra unescaped pipe adds a column, and the row fails the six-column rule. The same declaration feeds `gal prompt-check`, the documentation route, and the refining baseline. Other Markdown tables keep their parsing. A JSON `Criteria` cell writes a pipe as `|`.

### Check kinds and judgment review

A mechanical check has a fixed result and runs as a test engine unit, and a review agent decides a judgment check.

The [judgment review protocol](../plugins/gal-core/workflows/coding.md#check-classification-and-judgment-review-protocol) defines how every judgment check reports and repeats.

- A task that changes `README.md` or English `docs/` records each new or changed claim in `.dev/plans/<slug>.claims.md`, with the columns `ID`, `Document`, `Claim`, `Code`, and `Proof`.
- The claims check lists every location, coverage, and proof failure in one report.
- Blank lines, headings, table separator lines, and code fence marker lines need no row.
- Coverage applies to `README.md` and English Markdown files under `docs/`, and not to `docs/i18n/`.
- A dispatched finalize review compares only the claims rows that need it, and the `gal` binary carries the other verdicts forward.
- A dispatched finalize review that misses a requested claims row is a format error.
- A finalize gate at a new HEAD opens another round after a review that asks for a revision, even when no test is selected.
- No fourth finalize round opens, and the stop lists every unresolved test unit, review row, and claims failure.

Task-stage AUDIT runs only when the AUDIT decision of a task requires it.

- A task with no `**Risk**` field requires AUDIT.
- A `**Risk**` value of `security`, `data-migration`, `concurrency`, or `public-api` requires AUDIT.
- An unknown `**Risk**` value requires AUDIT.
- A task File under a Protected Path requires AUDIT.
- Protected Paths that cannot be read require AUDIT.
- A task File that names no directory requires AUDIT.
- With `PROSE_AUDIT: required` in the prompt header, a task that lists an English document requires AUDIT.
- When no condition applies, `**Risk**: none` requires no AUDIT.
- `gal refining-check` lists every unchecked task with a missing or unknown `**Risk**` value as a failure for the owner.

The ORCHESTRATOR dispatches, advances state, checks contract boundaries, controls rounds, and checks evidence binding. It does no semantic code review.

English `docs/` is the only documentation baseline that blocks landing and release, and translations are a separate batch after release.

### Task verification and recovery

When an ordinary noninteractive Windows PowerShell probe launches a console program with `Start-Process`, TESTER uses `-NoNewWindow`. Keep the probe's wait behavior, stream redirection, and exit-code handling. If the test explicitly observes a console or window, follow the plan's isolated desktop or owner acceptance. A new console can make a terminal visible and temporarily move foreground focus.

The implementer runs only `cargo check -p <changed-crate> --tests` on each changed crate, records the full regression as `NotRun`, and leaves it to the ORCHESTRATOR. TESTER runs only the scope that `gal test-run --mode task` selects for the current task. A whole-crate acceptance command is not a valid selection. An unresolved caller scope is recorded as a scope-gap and never widens the selection. Each schedulable unit stays within 300 seconds, excluding the shared compile. The shared Cargo inputs compile once per commit per platform, and each run reports one complete problem list. At TEST entry, before dispatch, GAL takes the task's test result from `gal test-run --mode task`. The run record is under `.dev/pipeline/<plan-slug>/test-runs/`. Investigate a failed or unfinished record before continuing. When the run reports an issue, GAL dispatches no TESTER. Only a selector-confirmed documentation task skips these regressions and TESTER, and a Markdown extension alone never grants that. TEST and AUDIT receipts list each executed command with its duration and unit, and mark commands owned by another role `NotRun`. These timings are diagnostic. For a bounded task, the TESTER copies `selected` from the manifest and writes `results` as `[]`. The runtime fills `results` from the spec-named manifest at write-back. A supplied non-empty `results` array must match the manifest values exactly. A rejected write-back names the field and the item index. When the execution binding changes between TEST and AUDIT, the AUDIT entry rejects with `bounded selection pointer binding mismatch` and tells the operator to rerun TEST on the current binding before AUDIT.

A passed TEST advances to AUDIT only when the task requires it, and otherwise to convergence. See [Check kinds and judgment review](#check-kinds-and-judgment-review).

The independent TESTER writes its probe under `.dev/pipeline/<plan-slug>/<task>/red-proof/`, outside the two isolated checkouts. It tests observable behavior through declared public entries or existing public APIs. It can use public input and output fields present at base, but not private structure or fields added by the task. Both checkouts share one target directory. Once the writer stops, GAL removes registered worktrees under that directory whether TEST passes or fails, while retaining the probe and receipt. If the writer state or cleanup is unconfirmed, record the path, cause, and recovery action. Do not pass until cleanup is safe. Plain `no-routing` creates no checkout.

For a first routed TEST ending `timeout-midrun` or `workdir-changed`, only `legacy_interactive` can automatically use one host-subagent TEST. Confirm the writer stopped, repair changes when needed, and confirm a clean workdir, matching task and HEAD, and verifiable pinned host identity and capability. Resolve an open repair handoff before host OPEN and keep the original pin. A host TEST needs an explicit PASS receipt, complete evidence, and successful cleanup before AUDIT. Record `Verification Independence: DEGRADED_HOST_SUBAGENT`. If dispatch fails or evidence is insufficient, hand back to the owner without a second host TEST. A completed assertion failure follows the normal fix flow. Guarded `codex_stop_v1` uses Human Handback and never automatically degrades. Closeout verifies the prior routed result and the completed host evidence for the same run, host, and final SHA. Its `degraded_phase: task=<id> phase=test reason=<state>` line identifies the original failure.

At TEST entry, final SHA drift is accepted only if the recorded commit is an ancestor of HEAD, the task Files list is nonempty, and neither side of any changed or renamed path matches that list. The entry updates the final SHA and adds one Deviation. Other drift is rejected.

AUDIT entry applies the same ancestry and Files conditions to final SHA drift. GAL then runs the task-level evidence query on the HEAD tree. When the query passes, AUDIT updates the final SHA and adds one Deviation. When it does not pass, AUDIT refuses and directs the operator to run TEST first. The message names the query reason. For `unit-miss`, it lists each missed unit with its reason. On drift, a unit without established input coverage counts as missed with `coverage-unestablished`, even when the tree is identical. After a plan-only commit, a `GAL_` variable that TEST did not have makes the units miss with `environment-changed`. AUDIT refuses drift for a documentation task with a verification record without running the query. For a task with an Acceptance Contract, the bounded selection pointer may keep the tested commit when the query passes on the current final commit. A changed run still causes the binding mismatch rejection. AUDITOR does not run test commands. It cites TESTER evidence for test results and records tests as `NotRun` in the `Timing` field.

The task-level evidence query passes when the record that `test-run.current.json` names exists, holds the current contract digest and no issue, holds at least one evidence unit, and every evidence unit hits the shared evidence index on the queried tree. Listing units are not evidence units. The record path must resolve to a file under the repository root. The query accepts only `passed` and `skipped` units, and a skipped unit is cited as skipped. Otherwise it reports the first reason that applies, in this order: `no-run-record`, `record-outdated`, `contract-changed`, `issues-present`, `no-evidence-units`, `unit-miss`. `record-outdated` covers a record without a contract digest, a record with `task_contract_digest` and no task, and a unit without an identity field. `unit-miss` adds the unit key and the unit reason. Converge queries the tree of the final commit of each task, so a later dependency change does not fail an earlier task. AUDIT drift and finalize query the HEAD tree.

The following rules apply to a task without a documentation verification record. When a guarded TEST reports `Verdict: PASS` and the query does not pass, GAL writes `Verdict: NotRun` with the query reason. Without a passing query, converge fails the `phase-test` row, even when the prompt holds `Verdict: PASS`. The host AUDIT entry also refuses until the query passes, even without drift. A record without a contract digest, such as one written before this change, reports `record-outdated`. Replace it with a new TEST run in `task` mode.

Goal verification reuses the TESTER evidence for the same HEAD. It runs no tests or builds, and it reports a gap when that evidence is missing.

Finalize reuses a task result when the query passes on the HEAD tree. The record does not need to name the current HEAD. When the query does not pass, finalize runs the task `Acceptance` commands again, and the receipt names the reason and each missed unit.

The default 1200-second limit applies to the routed TEST dispatch, not the preceding regression or total end-to-end time. The owner runs the real-executor acceptance at the specified workload scale. It passes only when one routed TEST completes in under 1200 seconds with a valid receipt, an effective independent probe, successful cleanup, and no degrade. Record pre-dispatch regression and end-to-end durations separately.

### Test Engine

`gal test-run` selects, builds, and runs tests. A run with no issue exits 0, and a run with issues exits 1. The command prints `TEST_RUN: <path>` for its record. A stage that outlasts the heartbeat interval prints `TEST_RUN_HEARTBEAT: <stage> <elapsed seconds>` lines. Before a run waits for a capacity budget that another holder has, it prints `TEST_RUN_WAIT: capacity budget` to stderr. The capacity comes from the [`testRun`](configuration.md#test-run-capacity-testrun) object of the machine config, and an absent value follows the CPU count. After each acquire of the capacity budget, the run prints `TEST_RUN_CAPACITY: unit_capacity=<n> unit_capacity_source=<config|auto> memory_mib=<m> memory_mib_source=<config|auto> scope=<scope> scope_reason=<reason>` to stderr. A run acquires the budget more than once, so it prints one line per acquire. Each acquire reads the config again, so an edit during a run applies to later stages.

The record `run.json` holds the stages with their times and `wait_ms`, the units, and the issues. Each unit has `stdout.log` and `stderr.log` files. A run with `--prompt` writes under `.dev/pipeline/<plan-slug>/test-runs/`. A run without `--prompt` writes under `.dev/pipeline/test-runs/`.

A run also keeps a `progress.json` file beside `run.json` while it runs, so that a reader can see how much of a long run is left. The run writes the file when the selection is complete, before any unit starts, and writes it again each time a test unit ends. The file holds `schema_version`, `run_id`, `selected`, `total`, `done`, `capacity_wait_ms`, and `updated`. `selected` is the number of selected units. `total` is the same number until the units stage knows its jobs, and then it is the number of test units of that stage. The listing jobs do not count. `done` is the number of test units that ended, including units that the run cited from an earlier pass. `capacity_wait_ms` is the longest time that one unit waited for a capacity slot. When the selection is complete, the run prints `TEST_RUN_PROGRESS: done=<n> total=<m>` to stdout, and it prints the line again after each `TEST_RUN_HEARTBEAT:` line. The format of the heartbeat line, the content of `run.json`, and the exit code do not change. A failure to write `progress.json` does not fail the run.

The record can also hold `notes` and `selection_base`. A note has a kind, a path, and a detail, and it does not change the exit code. The kind is `no-tests`, `cfg-unknown` or `narrowed`. In task mode, the precheck gives no `scope-gap` for a dirty or untracked file that a non-compile path covers, because the run reads its committed version. It records a `narrowed` note for each such file and prints one line to stderr. The claims table of the plan and `.dev/project.md` stay gaps. A record without notes has no `notes` field. `selection_base` is the full commit id at which the diff of the selection starts, and a record whose selection resolved no base has no `selection_base` field. Failures mode does not read the `selection_base` of the previous record.

A run also does the claims check of its plan:

- A run with a prompt whose diff changes a covered document, in a plan without a claims table, reports a `claims-table` issue for each changed line.
- A run adds a cited case that has no reusable result to its selection, and a later run reuses the pass.
- A run without a prompt does no claims check.

The command has three modes.

- `--mode task --prompt <prompt> --task <task>` selects the declared `cargo test` commands of `Acceptance` and `Baseline`. For a changed function, it also selects the tests in the module of the function's source file and the tests in the modules of its direct callers. When the name has several definitions, is a trait method, or is defined inside a macro, GAL cannot tell which callers reach the changed definition. It then selects the callers of every candidate definition and records why in the unit reason, instead of reporting a `scope-gap` issue. Failures mode does the same. Task mode diffs from the own base of the task. Let B be the Task Base Commit, H the head, and X the merge base of H and the integration branch that the plan declares. When X is neither H nor an ancestor of B, the integration branch was merged into the task, and the diff starts at B', a commit that merges B with X, which `git merge-tree --write-tree` builds without touching the working tree. Changes that came in from the integration branch are then not changes of the task. The reason of each code unit names B' and how it was built. When no integration branch resolves, or `git merge-tree` fails or reports a conflict, the diff stays B to H, which only selects more, and the reason says why. `gal boundary-check --range` or `--base` uses the same base, and its summary names it. GAL finds changed functions, callers, and tests with a text scan of the diff and the source files, not with a compiler call graph, so a change, a caller, or a test can be missed. When the changed function is a method of an inherent `impl` block, a use written `Bar::name(` cannot call it if `Bar` is not the type of the block and not `Self`, and no `as` rename and no `type` alias in the loaded sources gives the name `Bar`. GAL leaves such a use out, so `Vec::new()` does not select tests when `Foo::new` changed, and it records a `narrowed` note on the changed file that names the qualifiers and the files. A call with a receiver, such as `x.name()`, is never left out. A crate root file has no module filter, so in a crate root file GAL selects test functions by exact name instead of a module. An `Acceptance` command that uses `--workspace` is a `scope-gap` issue and is not run. An `Acceptance` command that names a package with no target selector and no filter is also a `scope-gap` issue and is not run. A `--doc` or `--bench` part of an `Acceptance` command is an `unsupported-harness` issue and gives no unit. GAL selects tests by the reader of an included file. A reader is an `include_str!`, `include_bytes!` or `include!` site that names the changed file, and an include in a comment is no reader. GAL runs the tests of the function that holds the site and of its direct callers. When the site is in a module-level `const` or `static`, GAL treats each function that uses that name as changed. When no test covers the reader, an integration test target that holds the const runs as a whole, and otherwise the path is deferred. GAL does not widen the selection to the whole package or its reverse dependents because of such a file. A deferred path gets a `no-tests` note whose detail starts with `finalize:` and names the path. The note means that task mode has no test for the path and that the first finalize round selects it, because round 1 selects from the branch diff. Deferred paths are an input that has a Cargo owner but no reader, `Cargo.toml`, `Cargo.lock`, a toolchain file, and a file under `.cargo/`. Deferred paths also include a reader path that no test covers or covers only in part. In the partial case the path gets its units and the `finalize:` note together. The TESTER handback lists every such path. A document with no reader gets no `finalize:` note, and a path that no Cargo target owns keeps its `unclassified-path` issue.
- `--mode affected --base <rev> --head <rev>` selects from the diff between the two revisions, and `--prompt` is optional. A full-suite trigger such as a `Cargo.lock` change selects the full suite. A root `Cargo.lock` that only changes workspace member versions does not trigger it. Other `Cargo.lock` diffs, a nested `Cargo.lock`, a root `Cargo.lock` that exists on only one side, and a `Cargo.lock` that cannot be read or parsed still trigger it.
  For package `gal-cli`, a change that its binary reads, or a crate that it depends on, does not select every integration test target. The selection reads `crates/cli/tests/command-families.json` from both the base and the head tree and uses the union of the two. It builds the module graph of `crates/cli/src` from the source text. A node is a module under `commands/`, a module under `gal/`, `init_repo`, or another top-level module such as `dispatch_script`. The mapping is direct and has no closure. A change in a module under `commands/` selects a target when one of its registered subcommands has that module as its handler. A change in a module outside `commands/`, such as `gal::<module>`, `init_repo` or `dispatch_script`, selects a target when one of its registered subcommands has a handler module that names it in one path step. A change in a top-level module of a workspace crate, such as `crates/pipeline/src/<module>`, selects a target when the source of the target, or the handler module of one of its subcommands, names that module, and a change in the `lib.rs` or the manifest of a crate counts as the whole crate. A change in the shared base selects every target and writes the reason. The shared base is the modules `pipeline::support` and `pipeline::receipt`, the modules `commands/support` and `commands/run_state`, `main.rs`, `commands/mod.rs`, `gal/mod.rs`, and the `Cargo.toml` and build script of the package. A change under `plugins/gal-core` selects a target that registers a subcommand whose handler module itself calls an embedded gal-core reader, a target that starts a subcommand that the registry lists as affected by the version stamp, or a target whose test source names a path that covers the changed file or lies under it. A path that the source writes one segment at a time names the whole tree, and the build script of the package is not read as test source. Task mode keeps only the targets whose subcommands have the changed module as their handler. A package that changed as a whole, through its manifest, its lockfile entry or a library, selects every target. A target that the registry does not list, a target marked `unchecked_launch`, and a registry that is missing, malformed, or has another version also stay selected. Each narrowing writes a `narrowed` note, and each kept target that the rule could not decide writes a `fallback` note, both with the changed path and the reason, to `run.json`. The unit tests of the `gal` binary are one test target. A change that maps to a module of `gal-cli` runs only the unit tests under that module, with the libtest filter `commands::<family>::`, `gal::<module>::`, `init_repo::` or `<module>::`, and the `run.json` unit shows the filter. A change under `plugins/gal-core` that reaches `gal-cli` only through the embedded core of `gal-engine` or the files that `projection` reads runs the unit tests under the modules that call an embedded reader directly or name `projection` directly, and a module that reaches `projection` only through an item that `gal-engine` re-exports is not seen, and a file that the binary includes directly with `include_str!` or `#[path]` runs the whole unit. A shared-base change, a path in a crate tree, a plugin change with another route or with no calling module, a registry fallback, a path that maps to no module, and any set of changes that holds one of these run the whole unit with no filter, and the unit reason says why. A change in a `commands/` family maps through its own subcommands only, and a node outside `commands/` maps through the handler modules that name it. The first round can miss a test that only an indirect path reaches, and it can miss a unit test in another family that uses the code of the changed family. The last finalize round runs every test and catches such a miss.
- `--mode failures --previous <run.json> --base <rev> --head <rev>` selects the previous units that need another run and the tests that the fix diff reaches. A previous unit that is not a listing unit runs again as a whole when the previous record holds no result for it or when another selection entry has the same id. A previous issue under a unit id, other than a `scope-gap` or `unclassified-path` issue, runs that unit again, or only the case that the symbol of the issue names. When a test unit, or one case of a unit, that runs again no longer exists at the head, it becomes a `scope-gap` issue instead of a unit. GAL does not copy previous issues, and an issue of this run does not remove a unit that runs again. An invalid record is a `scope-gap` issue. A record with another `schema_version`, with another prompt, or in the `test-runs` directory of another scope is invalid. When no selection entry has the id that a previous result or issue names, GAL removes one trailing numeric suffix at a time until an entry matches. For example, `unit-007-175` resolves to `unit-007`. An id other than a listing id that still matches no entry is a `scope-gap` issue when it belongs to a result that is neither `passed` nor `skipped`, or to an issue other than a `scope-gap` or `unclassified-path` issue. When every unit of the previous selection has a result, a failed listing unit such as `list-000` is a `scope-gap` issue that asks for a rerun in task mode. The path of a previous issue without a unit id joins the changed paths of this run, and such a path that the fix diff does not change gets a `no-tests` note and no unit. The fix diff always starts at `--base`, which is the head of the previous record. In failures mode, a --base other than the head of the previous record, or an incomplete previous record, is refused with a usage error. The refusal prints one line to stderr and writes no run record. The line states the reason when `--base` is no commit or the record is unreadable or has no head, names the recorded head when the heads differ, and points to task mode and affected mode when the record is incomplete. Failures mode with `--task` selects by reader like task mode. Without `--task`, as in finalize round 2 and later, failures mode widens such a file to its package and reverse dependents like affected mode.

A test in `crates/cli/tests` starts the `gal` binary through `common::gal_command!("<subcommand>")`, which runs the isolated copy, or through `common::gal_command_at!(<path>, "<subcommand>")`, which runs the binary at a path, such as a copy that the test made itself. Both macros check that the target registered the subcommand in `crates/cli/tests/command-families.json`, and the test fails before any process starts when it did not. Add the subcommand to the `subcommands` list of the target in the same change that starts it, because the selection reads the same list. `common::cargo_built_gal_exe()` is the path of the cargo build and appears only as the first argument of `gal_command_at!`. A test that only copies, reads or digests the binary calls `common::cargo_built_gal_path()`. A target that starts the binary in a way that no macro checks, such as through a script, a fixture config, a `PATH` lookup or another process, sets `unchecked_launch: true` in its registry entry. The selection always keeps such a target, so use the flag only for that case. The guard test `only_registered_exceptions_name_the_cargo_built_binary` in `command_registry_guard.rs` fails when a target without the flag names `cargo_built_gal_exe()` anywhere else.

A changed document that a non-compile path covers needs no documentation check and no test. When every changed path of a diff is such a document, the run selects no unit and gives no `scope-gap` issue, and its record holds a `no-tests` note per path whose detail says only listed workflow files changed. A changed document outside `documentation.paths` and outside the non-compile paths still gives the `scope-gap` issue when nothing else is selected. In task and failures modes, a changed item that the selection does not fully cover with a unit or an issue gets a `no-tests` note whose detail starts with `ledger:` and names the item. GAL then selects no wider unit for that item. In affected mode, GAL widens such an item instead. For a library owner, the widened units cover the owner package and its reverse dependents. For a binary owner, they cover that binary target and every integration test target of its package. In that mode, a path that no Cargo target owns gets a `scope-gap` issue whose detail starts with `ledger:`. A path whose owners Cargo does not test gets a `no-tests` note.

In task mode, a change under a `cfg` attribute that GAL proves disabled on this platform gets a `no-tests` note that names the platform, and that item gives no unit. A change under a `cfg` expression that GAL cannot prove on this platform, such as a `feature` or `debug_assertions` condition, follows the normal rules and adds a `cfg-unknown` note that names the expression. A `cfg` expression that contains the `test` atom follows the normal rules and adds no note. In every mode, a changed Rust source that still exists at the head gets a `scope-gap` issue whose detail starts with `unreadable:` when its base or head version is not valid UTF-8.

Selection classifies four kinds of changed file as documentation: a Markdown file at the repository root, any file under `docs/`, Markdown under `.dev/`, and Markdown under `.claude/`. When selection classifies a changed file as documentation, the file matches `documentation.paths`, and the trusted documentation configuration is available, the documentation commands join the selection as units. This also applies when the diff selects Cargo tests or triggers the full suite. A diff that changes a file under `tools/writing/` gets no documentation unit. For a diff with a documentation path, a documentation configuration that differs from the merge base is a `scope-gap` issue and adds no documentation unit.

A task run with Cargo test units goes through the entry, precheck, selection, build, list, and units stages. When the precheck reports an issue, the run stops before the build, except in the build script case of the next paragraph, and one run can report several precheck issues. The selection stage still runs after a precheck issue. In task mode, the precheck reports a `scope-gap` issue when HEAD differs from `Task Final Commit` or when the worktree has a stray uncommitted file.

When the run has an `unclassified-path` issue and a workspace package has a build script, the run builds the head even when it selects no unit, so that the build can give the path an owner. In affected mode, the unclassified paths that the precheck reports do not stop this build, but another precheck issue can still stop it. When the head build gives such a path a build script owner, affected mode selects the tests of the owner package and of its reverse dependents. Task and failures modes give that path a `no-tests` note instead. A path that no declared build script input reaches keeps its `unclassified-path` issue. When the head build record holds no input declarations for a package with a build script, or the run has no head build record, every `unclassified-path` issue becomes a `scope-gap` issue that names the packages without declarations.

A run reuses a build that a slot still holds under the same build key, so sequential or concurrent runs of one commit can share one build. The build key covers the compile-input tree, the target triple, the toolchain identity, the test profile, compile-affecting environment variables, the `commit` of the build source, and its `dirty` state. A different target triple gives a different key. A different `commit` also gives a different key, so a commit that changes only documents causes a new build. The compile-input tree leaves out `.dev/state.md`, `.dev/plans`, `.dev/research`, `.dev/mistake-register.md`, `.dev/verify`, `.dev/release.md`, `.dev/release.zh-Hant.md`, and `.dev/golem-agents-legion-c4-architecture.html`. `.dev/project.md` stays in it because it holds the project commands and the documentation settings. For a build of the working copy, `commit` is the workspace HEAD. There, `dirty` means a build from a working tree with changes outside those non-compile paths and `.dev/pipeline`, or from a working tree whose git status GAL cannot read. For a build of a commit, `commit` is that commit and `dirty` is false. A test binary whose size or modification time differs from the build record, and whose SHA-256 also differs, causes a rebuild.

In affected and failures modes, the run compares the compile-input tree of the working copy with the one of the commit that `--head` names. When they differ, the run reports one `scope-gap` issue whose detail starts with `uncommitted:` and names both trees. The build and the units still run. A change only to a path that the compile-input tree leaves out, such as `.dev/state.md`, gives no such issue.

A run locks the build slots in slot-number order and takes the capacity budget after the slot locks. A run can wait for another run, and the stage records the wait in `wait_ms`.

Every run on one machine shares one capacity budget. The budget is a set of capacity slots, and each slot is one lock file in `~/.gal/state/test-run-capacity/`. The number of slots is `unitCapacity` or `memoryMib / 512`, whichever is smaller, from [Test-Run Capacity](configuration.md#test-run-capacity-testrun). A listing job or a test unit takes one free slot before its time limit starts, and it frees the slot when it ends. A build takes every slot in slot-number order and waits for each one, so builds from different worktrees wait for each other. When a run has to wait for a slot, it prints `TEST_RUN_WAIT: capacity budget` on stderr. The operating system frees the slots of a process that exits.

Each time a run opens the budget, it prints one `TEST_RUN_CAPACITY:` line on stderr. The line ends with `scope` and `scope_reason`, and the run record holds the same two values in `capacity_scope`.

| `scope` | `scope_reason` | Meaning |
| --- | --- | --- |
| `machine` | `default` | The run uses the slots that every run on the machine shares. |
| `worktree` | `no-state-root` | GAL found no user home, so the run uses slots in its own `.dev/pipeline/<plan>/` directory. |
| `worktree` | `state-root-unwritable` | GAL cannot write the machine directory, so the run uses slots in its own `.dev/pipeline/<plan>/` directory. |
| `nested` | `outer-run` | A test unit started this run. The outer run set `GAL_TEST_RUN_CAPACITY_DIR`, and this run uses its own slots below that directory. |
| `worktree` | `nested-dir-unwritable` | A test unit started this run, and GAL cannot write the directory that `GAL_TEST_RUN_CAPACITY_DIR` names. |

A test unit already holds one machine slot while it runs. The engine therefore sets `GAL_TEST_RUN_CAPACITY_DIR` for each unit that it starts, so that a `gal test-run` inside that unit does not wait for the slot of its own outer run. In this repository, `.cargo/config.toml` sets the same variable for `cargo test`, so the fixture runs of the test suite do not take the machine slots.

If the toolchain identity changes during the build, the run reports `build-failed` and writes no build record. If it changes while test cases run, the run marks the case and command unit results `invalidated` and reports `build-failed`, and a later run with the changed identity gets a new build key.

Each case unit and command unit has a limit of 300 seconds including setup and cleanup. A unit over the limit is a `timeout` issue, and a cleanup that GAL cannot confirm is a `cleanup-failed` issue. A run collects problems from different units in one issue list, and a failed case does not stop the other units.

When the run reports an issue, the pipeline TEST entry fails, prints the `TEST_RUN:` path with the issues, and dispatches no TESTER. After a run whose head equals `Task Final Commit`, the entry writes `test-run.current.json`, also when the run reports issues. For a run with a build slot, the entry also writes `test-slot.current.json`, and for a run without one it removes that file. When the record that the pointer names has no issue, the TESTER spec carries an `Executed Acceptance Selection` block with the `TEST_RUN:` path and a summary. A standalone `gal test-run` writes neither file. GAL refuses a record whose head differs from `Task Final Commit`.

For a retry, the TEST entry runs in failures mode only when `test-run.current.json` names a record of the same task at another commit. That record must also hold no `scope-gap` issue, no `unclassified-path` issue, and no issue without a unit id. That record is `--previous`, its head is `--base`, and `Task Final Commit` is `--head`. The run also selects the declared `Acceptance` commands of the task. When the previous record has no failed unit and the fix changes only plan files, the retry runs only those commands. Otherwise the TEST entry runs in task mode. The retry record also holds each unit of the previous record whose unit key did not run again, with its evidence, status, and selection entry. Such a unit has a `carried-<n>` id and a `carried_from` path, and the run writes no index entry and no output directory for it. When the previous record cannot be read or its contract digest differs, nothing is copied and the record reports a `retry-carry-unavailable` issue without a unit id.

Before the engine launches a unit, it looks for the unit in the shared evidence index at `gal/test-evidence/v1` under the git common directory. All worktrees of the repository share that index. For each entry with the same unit key, the engine reads the current values of the inputs that the entry recorded and recomputes the identity. An entry serves the unit only when its inputs have the same kinds and paths as the inputs of the unit, the result equals the identity of the entry, the entry holds a passed result under the current scan rule version, and the entry digest matches. A skipped result has its own entry file, `<identity>.skipped.json`. Only the task-level query cites it, and only as skipped. While the output of the original run exists, the output hashes must also match. A served unit launches no process. Its run record holds a `citation` with the original tested commit, run record path, build ID, and binary hash, plus the applicable commit and the decision basis.

A unit that no entry serves records one reason: `no-identity`, `no-record`, `record-corrupt`, `output-mismatch`, `toolchain-changed`, `environment-changed`, `coverage-unestablished`, `input-set-changed`, or `input-changed`. `input-set-changed` means that the inputs differ in kind or path apart from the environment variables. When the environment variables differ, the reason is `environment-changed`. After a source fix, the engine runs the units that get a new identity and serves the other passed units from the index.

A run for a task writes the immutable contract digest of the prompt as `contract_digest`, and the digest of that task as `task_contract_digest`. `task_contract_digest` covers the block of that task and the shared sections of the prompt, so a change to the block of another task keeps it. When a record has `task_contract_digest`, the task-level query compares it for the task that the record names. Otherwise the query compares `contract_digest`. Checking a task, adding a commit note, updating `## Status`, and writing the Test Results or Review Results subsection of a task keep the digest. Changes to requirements, TP Criteria, Files, Depends, or the acceptance mode change it. A `task` mode run can skip the build when the record that `test-run.current.json` names has the same contract digest and selection and every one of its units hits. A run that skips the build has no build stage and launches nothing. Its record has `build_skipped` set to `true` and a null `build_id`, and each citation keeps the original build ID. After a contract change, the run builds first and then queries each unit.

`--evidence-only` is accepted only in `task` mode, and another mode exits 64. `task` mode accepts `--head` only with `--evidence-only`. Without `--head`, the run queries the Task Final Commit of the task, which is the commit note of its checked bullet or else `Task Final Commit` under `## Status`. When neither names a commit, the run exits 1 and does not fall back to HEAD. The run queries the recorded units and does not build or launch. A passing query exits 0. Otherwise the run exits 1 with one `scope-gap` issue whose detail starts with the query reason.

### Red-proof and repository verification

For behavior changes, the independent TESTER authors one behavior test and runs the unchanged test and command against isolated Task Base Commit and Task Final Commit snapshots. The receipt records exactly one kind: `red-proof: assertion` when base reaches and fails the intended assertion and final passes, or `red-proof: missing-symbol` only when the task declares new public items on the `Change` line of its `**Change**` block, one item per backtick span, each declared path contains at least the symbol name, and the intended assertion uses a declared item. `A::B|C` shorthand does not declare `C`; declarations may be types, traits, functions, methods, associated items, consts, statics, modules, or enum variants, and cannot be fields. Every base diagnostic must belong to the allowed name-resolution class and map to a declared item by the match rule, with no other base errors; the unchanged test and command must pass at final and reach the intended assertion. For Rust, allowed codes are `E0412`, `E0425`, `E0432`, `E0433`, and `E0599` only when a method, associated item, or enum variant is added to an existing type. Other toolchains use the equivalent name, export, or member not-found diagnostic and the receipt quotes its original text. Missing-field diagnostics, including Rust `E0560` and `E0609`, type mismatch, borrow, trait-bound, and all other errors never qualify. A diagnostic matches when its unresolved name equals the last segment of a declared path; if it prints a path, the shorter printed or declared path must equal the trailing segments of the longer. The receipt lists each base diagnostic's code or class, named symbol, and matched declared symbol. Any diagnostic that fails these conditions makes the whole run not red-proof. Setup failures, zero selected tests, and environment failures remain not red-proof. A test whose intended assertion targets only existing behavior must use `assertion`. Document-only tasks record why behavior red-proof does not apply. The tester does not alter the formal final commit.

The repository verification driver uses six sections: Launch, Doctor, Drive, Evidence, Cleanup, and Helpers. It includes an indexed feature journey, end-to-end proof, and a drift-maintenance loop. Cleanup may remove only directories created by the current attempt after validating the absolute root. Keep evidence outside the cleanup target and never delete existing worktrees. Record maintenance failures as `doc-drift`, `harness-gap`, or `product-gap`, not as document success.

Use the repository verification driver to exercise documented CLI journeys and maintain their evidence. When a costly state-machine failure depends on transition sequences that handpicked tests may miss, consider bounded exploration using the [formal verification skill](../plugins/gal-core/skills/formal-verification/SKILL.md).

### Trimming, deletion, and comments

Before trimming or deleting code, configuration, or contract text, identify protected behavior and conditions at their source locations. Check direct references and dynamic runtime reachability, then confirm equivalent guard coverage after the change. Search results are leads, not deletion evidence. Preserve conditional guards unless location-backed evidence supports changing a condition to unconditional behavior. If reachability or equivalence is uncertain, defer the change with `upgrade when <condition>` and an observable trigger.

The no-comments rule applies to added or changed content. The five exceptions are legal notices, public API documentation, safety invariants, external compatibility, and necessary tool directives. First encode a constraint as a type, assertion, or test, then remove only prose made redundant by that constraint. Keep necessary safety knowledge and conditions. Explain new suppression directives and audit them. Do not broaden existing suppressions. `MUST KILL` is a bounded proposal and does not authorize scope expansion.

### Mistake register and consumer matrix

The mistake register has `Recurring Mistakes` and `Subsystem Failure Modes` sections. Reviewers read it before review. Update it from evidence when a correction establishes a recurring mistake, and during wrap-up or finalize. Do not create duplicate entries from the same evidence or state an unknown cause as established.

For a task that produces a shared trait, CLI signature, or template contract, include a Blast-Radius Consumer Matrix covering direct and indirect consumers. Identify consumers by task files or compatibility evidence. Every architecture review checks four design red flags, regardless of which workflow produced the plan: Split ownership, Two ways, Hand-synced list, and Importable internals. The four Verification Impact flags determine the required verification layers and must remain explicit in the prompt. The plan template owns the flag grammar, prompt generation preserves the flags, and reviewers assess whether each declaration is truthful.

For every required matrix, record each consumer's impact, owning task or compatibility evidence, safety premise, proof grade, and evidence. Consumers sharing a premise may cite one execution with its scope. Existing matrices remain valid under the contract in force when written, and exempt tasks still need no matrix. Before designing around existing behavior, use [blast-radius](../plugins/gal-core/skills/blast-radius/SKILL.md) to check the premise. If execution evidence is missing, record the attained grade and `unproven`, then obtain proof or choose a design independent of the premise.

Before using a prior measurement to choose a design, check its original conditions and results with [benchmark-checklist](../plugins/gal-core/skills/benchmark-checklist/SKILL.md). Auditors use these skills as needed within their independent performance and security scope. Testers use the checklist in `bench` mode only when the plan explicitly flags a performance target. An `inconclusive` mandatory measurement does not satisfy acceptance. Receipt `Timing` is diagnostic and does not trigger a benchmark.

### Finalize L4 results

Each relevant L4 cell records both `new-trust-boundaries` and `guard-preservation`. Each result has `result`, a nonempty `reason`, and nonempty `evidence` locations. Use `pass` or `not-applicable` for each result. The outer cell uses `PASS` when both results pass and `N/A` only when both are not applicable. A failing outer result cannot be overridden. Evidence locations must be repository-relative paths with positive line numbers that resolve to existing files and lines.

See [pipeline execution](#pipeline-execution-start-pause-resume), [finalization](#finalization-artifact-persistence-and-cleanup), and the source contracts in `plugins/gal-core/conventions/task-quality.md`, `plugins/gal-core/workflows/coding.md`, and `plugins/gal-core/commands/gal-finalize/SKILL.template.md`.

## Internal Subcommands and Automation Gates

The subcommands below are invoked automatically by workflows and do not form part of the public `/gal` command surface. They appear primarily in diagnostic logs and gate outputs:

| Subcommand | Workflow Phase | Primary Function |
| --- | --- | --- |
| `gal planning-check` | Planning | Validates structural requirements for initial plans. Its `diagram-orientation` check rejects `LR`, `RL`, and `BT` Mermaid flowcharts under `## Diagrams`. Its `diagram-format` check rejects non-Mermaid diagrams unless exactly one valid `<!-- diagram-format: text; owner: "<owner verbatim>" -->` marker quotes the owner's explicit chat request for a non-Mermaid diagram. |
| `gal refining-check` | Refining | Validates structural consistency in source plans. |
| `gal prompt-check` | Prompt Generation | Validates prompt schemas. Use `--assemble-dry-run` to test task assembly. |
| `gal pipeline-preflight` | Pipeline Entry | Entry verification gate. Must return `pass` before code modifications begin. Use `--terminal-reverify` during recovery. |
| `gal boundary-check` | Pre-commit | Compares modified files against the task's allowlist. For a prompt or source plan, the allowlist is the task's **Files** field only, as described under [Task File Sets And Criterion Freeze](#task-file-sets-and-criterion-freeze), and a missing or malformed field gives `NotRun`. For a raw spec, the allowlist starts from the backticked paths in the task's entry under `## Tasks`, read up to the next task entry or `###` heading, after trusted proof commands are removed. When a named path is the subject of a line under `## Files to Create or Modify`, every backticked path on that line joins the allowlist. When the entry names no path, the allowlist is every path under `## Files to Create or Modify`. The running plan's prompt, source plan, and `.dev/state.md` are always exempt. `--boundary-kind state-recording` uses a fixed allowlist and does not read **Files**. |
| `gal pipeline-converge-check` | Task Convergence | Runs three bookkeeping checks: the checkboxes agree across the three surfaces and mark the task complete in each, the task's recorded commit note resolves to a real commit, and `Current Task:` no longer names the task. It also classifies each required phase (`implement`, `test`, `audit`) from its latest dispatch log as `dispatch-offload`, `recovered-in-conversation`, or `in-conversation`. An unterminated attempt or a malformed attempt log fails the receipt closed. A `.log` file counts as an attempt log when its name starts with the attempt token of `gal` or its content holds a `GAL-DISPATCH-LOG` line. The check skips any other `.log` file in the task directory, such as command output that a subagent saved, and reports its name as `advisory` in `attempt-log-integrity`. |
| `gal pipeline-handback-check` | Pipeline Exit | Returns the next continuation decision after each converged task: `continue`, `goal-verified`, `human-required`, `retry-ceiling`, `stop-at`, `design-defect`, `format-repair`, or `gal-defect`. It consumes the `goal_backward` checkpoint. Terminal decisions carry `continue_action: none`. Failed host dispatch evidence appears as `host_dispatch_evidence: fail` in the receipt and never yields `goal-verified`. The evidence check validates the chronologically latest attempt of each task phase against the preflight pin, so a superseded earlier dispatch mode does not veto a valid later completion. A routed `no-writeback` result also needs an earlier completed attempt that passes the same checks. |
| `gal pipeline-log append` | Global | Writes structured entries to pipeline event logs. |
| `gal pipeline-clean` | Finalize | Cleans up temporary artifacts in `.dev/pipeline/<plan-slug>/`. |
| `gal state-merge` | Finalize | Deterministically merges `.dev/state.md` tables by plan key. |
| `gal finalize-check` | Finalize | Validates zero-trust preconditions during finalization. |
| `gal dispatch-script` | Dispatch | Generates control-plane dispatch blocks, including `OFFLOAD` directives. |
| `gal dispatch` | Dispatch | Raw execution entry point bypassing provenance tracking and write-back gates. |

For maintainer commands (`gal restore`, `gal release`, `gal release-notes`, `gal marketplace-snapshot`), see [CONTRIBUTING.md](../CONTRIBUTING.md#maintainer-subcommands). For development refresh setup, see [Refreshing a development checkout](../CONTRIBUTING.md#refreshing-a-development-checkout).

## Additional Lifecycle Operations

### Agent Contract Resolution

Before dispatching tasks, `gal` locates the authoritative contract (`agents/golem-{implementer|tester|auditor}.agent.md`), reads its content, and embeds it directly within the task specification. Because task specifications are entirely self-contained, remote executors never need access to control node paths.

Contract resolution searches four tiers in order of precedence:

1. `workdir`: The normalized `--workdir` path, or its immediate `plugins/gal-core` subdirectory.
2. `ancestor`: The nearest parent directory recognized as a GAL source root.
3. `exe-side`: Directory adjacent to the running `gal` binary.
4. `embedded`: Embedded source files extracted to `~/.gal/embedded-src`.

The `workdir` location takes highest priority. This ensures local checkouts containing `plugins/gal-core/` remain authoritative even if an older binary runs from `PATH`. When managing source checkouts, inspect the `contract_source` entry in `Dispatch:` log headers to detect version drift.

Handling resolution failures:

- **Corrupted source root**: If the highest-priority root contains unreadable or non-UTF-8 contracts, dispatch halts immediately with an error naming the affected path. Resolution never falls back to lower tiers automatically. Resolve file errors in the designated root.
- **Embedded-source materialization failure**: If all higher-priority tiers miss and embedded content exists but cannot be staged, extracted, or atomically swapped, GAL reports the failed operation, path, and underlying I/O cause. This is distinct from an absent embedded payload. Pipeline dispatch, `gal init`, `gal refresh`, and `gal render-adapters` preserve this error at their existing source-resolution boundaries. Inspect the named path and repair the GAL home or reinstall GAL.
- **No valid roots found**: If all tiers fail to yield a contract, dispatch exits with code 1. Resolve this by reinstalling `gal` via your package manager or running commands from a valid source checkout.

Raw `gal dispatch` executions and raw task specifications bypass contract resolution, omitting `contract=` and `contract_source=` fields from logs.

### Session Wrap-Up vs. Finalization

The `/gal wrap-up` command pauses active sessions without completing plans. It consolidates handoff notes into the execution prompt, updates session tracking in `.dev/state.md`, and commits changes to allow resuming from any supported runtime. It does not close the plan. Use `/gal finalize` to close completed plans, and use `/gal wrap-up` when pausing work in progress.

## Git Workflow Helpers

### Commit Message Generation (`gal commit-msg`)

The `gal commit-msg` command powers the `git-commits` skill and the `git-commit-msg` command. It determines commit types and scopes deterministically from staged file paths and Git state, ignoring diff bodies and commit messages:

- `gal commit-msg --context`: Outputs formatted context for staged changes (file lists, baseline subject lines, and diff hunks) for model reference.
- `gal commit-msg --print`: Outputs the deterministic type-and-scope subject line directly.
- `gal commit-msg <file>`: Functions as a Git `commit-msg` hook, populating empty commit templates from staged changes without overwriting existing drafts.

The `git-commit-msg` command generates message proposals without creating commits. In contrast, the `git-commits` skill creates commits directly when explicit user intent is confirmed.

### Git Filters (`gal clean` and `gal smudge`)

The optional `gal-config` filter removes machine-local settings from tracked repository files:

```bash
git config filter.gal-config.clean "gal clean"
git config filter.gal-config.smudge "gal smudge"
```

Git invokes these filters during checkout and commit operations. Ensure `gal` is available on system `PATH` to avoid commit failures caused by filter errors.

## Version and Translation Checks

### Version Information (`gal update`)

`gal update` prints the installed version and the upgrade command for each package manager: Cargo, WinGet, and Homebrew. It does not install an upgrade. Upgrade with the package manager that installed `gal`. An unknown option returns a usage error.

### Translation Freshness (`gal translation-freshness`)

Run `gal translation-freshness` from the repository root. With no arguments, it checks the translations of the allowlisted English documents, which include this guide. It prints one row per translation with a `STATUS` and a `NOTE`, followed by a summary of `current`, `stale`, and `missing` counts. The status values are:

- `current`: the translation's `source_commit` stamp matches the latest commit of its English source.
- `stale`: the stamp does not match the latest source commit. The note reads `source advanced to <hash>`. When the stamp is not a commit hash, such as `PENDING`, the note reads `unstamped (PENDING)`.
- `unexpected`: a full translation of a document that is not on the allowlist.
- `missing`: an allowlisted document has no translation.

The command exits with code 0 after it prints the report, so read the status column to decide whether a translation needs an update. Two options change the output. `--coverage` lists the English-only and translation-only documents. `--pair <source> <translation>` checks one pair.

## Visual Documentation Helpers

### Decision Tree Charts (`text-flowcharts`)

The [`text-flowcharts`](../plugins/gal-core/skills/text-flowcharts/SKILL.md) skill generates monospaced ASCII and Unicode decision trees for documenting branching logic, pipelines, and state transitions. In Claude Code, invoke it via `/text-flowcharts`. Plan diagrams default to Mermaid `flowchart TD`, and this skill is used only when the owner explicitly requests a text flowchart.

Charts trace individual records from entry points through sequential conditions to terminal outcomes. The visual notation uses standard characters:

| Flow Element | Notation Characters |
| --- | --- |
| Lines and corners | `│ ─ ┌ ┐ └ ┘` |
| Junctions (branch, merge, cross) | `├ ┤ ┬ ┴ ┼` |
| Directional arrows | `▼ ▲ ▶ ◀` |
| Success outcome | `√` |
| Intentional skip | `>>\|` |
| Rejected or terminated path | `×` |

These characters render cleanly across standard monospaced fonts without requiring special terminal fonts. They preserve alignment in GitHub pull requests, review comments, and terminal emulators. Output avoids emoji to maintain readability on legacy terminals. Use decision tree charts when workflows contain conditional branches. Simple linear procedures are better expressed as numbered lists.

## Writing Quality in Messages and Artifacts

Compare each material factual assertion in the actual unsent draft with specific available support. Remove or qualify unsupported claims; missing completion evidence does not establish that work never started. Honor requests for only the artifact unless a higher-priority host instruction requires otherwise. This is a current-agent semantic review obligation, not an automatic fact-checking or output-interception guarantee.

Before delivering any human-facing message, including progress and specialist reports, review the unsent draft in process for accuracy, readability, and complete meaning. Write for the actual recipient's background. Distinguish facts from the request, supplied materials, and actual tool observations from inference, assumptions, suggestions, placeholders, and future commitments. Do not treat a fact as invented merely because it came from a tool rather than the request.

When a configured checker is available and its locale profile applies, use it on the unsent draft. Retain the distinction between discovering instructions, loading them, running a tool, and intercepting output. A file check cannot inspect already streamed chat. A clean result proves only the configured deterministic checks, not factual accuracy or readability.

If findings require repair, make at most two attempts. Recheck each revision and preserve facts and protected content. Reject and roll back a change that alters meaning. With advisory findings only, interactive delivery may use the last semantically valid draft and disclose unresolved issues when relevant. If an optional checker is unavailable, continue self-review and report the limitation once until availability or its effect on delivery changes. Do not recursively lint the checker's own status messages or dispatch an auditor for each message.

For a complete report through either transport, use the wrapper with `--transport cli` or `--transport mcp` before `--files`, or combine the transport with `--required`. CLI is the default. The official MCP route retains the same normalized findings and run metadata. Raw upstream diagnostics alone do not supply the complete GAL report. Operational failure, including MCP schema, deadline or cleanup failure, exits with code `2`.

A required artifact gate stops on hard findings or operational failure, including unavailable, crashed, or timed-out checks. Advisory findings alone do not block unless another explicit required criterion says otherwise. Report the blocking location and remedy. Where the workflow requires `PROSE_AUDIT`, it remains mandatory as a separate semantic review. textlint cannot replace it. Contributor commands and report details are in [`CONTRIBUTING.md`](../CONTRIBUTING.md#writing-quality-checks) and [`tools/writing/README.md`](../tools/writing/README.md).
