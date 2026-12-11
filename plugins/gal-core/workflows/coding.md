# Coding Flow

## Bounded Acceptance Contract

Plan the TP before implementation, implement the behavior, then verify the TP. New tasks declare `Acceptance Contract: {"version":1,"mode":"final-only"}` in their task fields. Use `differential` only when a covering TP explicitly requires a before/after proof. A missing or unknown mode in a versioned declaration is invalid. Unversioned prompts retain their original contract and require an explicit migration before adopting this mode.

Select `Baseline` and `Acceptance` separately. Reuse valid immutable results across TEST, TESTER, AUDIT and later gates. A new task or consumer does not itself invalidate a baseline. Run only uncovered or invalidated obligations. A new independent probe, base checkout, red-proof or complete suite is not required for final-only. Independent review still evaluates behavior and evidence.

TESTER runs only the scope that `gal test-run --mode task` selects for the current task. No other scope grants a command, and a whole-crate acceptance command is not a valid selection. The only selection widening exception is the cited test of a claims table row, defined in the [judgment review protocol](#check-classification-and-judgment-review-protocol). An unresolved caller scope is recorded as a scope-gap, and it never widens the selection. Unknown ownership, syntax, harness, capacity or cleanup is a scope-gap, and it never widens the selection. Each schedulable unit stays within 300 seconds, excluding the shared compile. Compile the shared Cargo inputs once per commit per platform. Report one complete problem list per run, not one failure at a time.

A manual TP must not start its own complete or affected-suite run. When a TP needs whole-suite evidence, it uses the first finalize round of the plan, which selects the complete or affected suite once. Later rounds rerun only the previous failures and the tests the fix affects.

Finalize-stage tests run only through `gal finalize-check`. An affected or failures result from a direct `gal test-run` call is not a finalize round and is not finalize test evidence.

Build shared Cargo inputs once, list the selected artifacts, and run exact cases with `--test-threads=1`. Each schedulable unit includes setup, child processes and cleanup within 300 seconds. Reserve cleanup time. Use bounded parallel execution only when resource independence is declared and verified. Unknown ownership, syntax, harness, capacity or cleanup is a named scope-gap. Zero completed cases and exit 0 alone do not prove acceptance.

The versioned TEST receipt contains `Acceptance Evidence:` JSON with `version`, `mode`, `selected`, `completed`, `failed`, `results` and `differential`. Selected and completed IDs must match and be nonempty. `selected` copies the manifest unit IDs. The TESTER writes `results` as `[]`, and the runtime fills it from the spec-named manifest at write-back. A supplied non-empty `results` array must match the manifest values exactly, in any order. Results reference validated immutable operations with original commit, output and custody. For final-only, `differential` is null. Differential additionally binds one unchanged probe, command and assertion to both commits and preserves the existing assertion and missing-symbol diagnostic rules. Failed evidence remains visible and cannot advance.

The initial bounded runtime supports final-only execution. Versioned differential requires paired execution provenance and returns a named scope gap until that provenance is supported. Typed differential fields alone are not execution proof. Legacy prompts keep their existing bound semantics.

Only the current task's `Acceptance` field authorizes Cargo commands. `Change`, `Criteria`, the Verification Map, and other tasks grant none. Acceptance must name a target selector and an exact filter. The runtime reads every complete command in document order and validates the whole group against the finite `cargo test` grammar in [docs/workflows.md](../../../docs/workflows.md#task-grounding-parsing-and-recovery) before it starts any command. It keeps the complete argv in source order and drops only an exact repeat. An unknown flag, a missing value, a mixed or missing scope, quoting, shell syntax, or `--no-run` rejects the group, and nothing launches. A legacy regression runs each declared argv in order and has no unit deadline. TESTER dispatches only after every required regression succeeds. A versioned task runs bounded units under the 300-second rule above. The two contracts stay distinct, and neither one widens the other.

For versioned TEST, the runtime binds the immutable selection to the attempt spec. The tester copies its `Bounded Selection` field into the receipt unchanged. TEST close validates that binding and the original operation records without running tests again. AUDIT resolves the same immutable selection from the placed receipt. Missing, altered, incomplete, or mismatched results fail validation.

## Check Classification and Judgment Review Protocol

This section is the only definition of the judgment review protocol. Other contracts and plan Acceptance reference it and define no comparison clauses of their own.

### Two Kinds of Check

- A **mechanical check** has a fixed result and runs as a test engine unit. Cargo tests, the writing lint, and the claims check are mechanical checks.
- A **judgment check** is decided by a review agent, and its result is not fixed. Doc-to-code semantic comparison, AUDIT, prose-audit, and finalize review are judgment checks. Every judgment check follows this section.
- An author's review of their own messages and drafts is a writing duty. It is not a pipeline check, and this section does not cover it.

### Claims Table and Claims Check

When a task diff changes `README.md` or English `docs/`, the implementer creates or updates the claims table `.dev/plans/<slug>.claims.md` and lists it in the task Files. English `docs/` never includes `docs/i18n/`. Finalize deletes the table with the plan files.

The table holds one row for each new or changed claim, with the columns `ID`, `Document`, `Claim`, `Code`, and `Proof`. `Document` is a path with a line range. A rewritten or weakened claim keeps its ID. A claim about commands, flags, output, paths, or other executable behavior cites a named test as `test: <package> <full test path>`. A TP ID is never proof. Design rationale, architecture explanation, and term definitions use `rationale: <one-sentence reason>`. A rationale row has no proof check, and it is still compared by a judgment check.

The claims check is mechanical and lists every failure at once:

- **Location**: the Claim text of each row appears in its Document line range. When lines move, update the range.
- **Coverage**: each new or changed line of `README.md` and of a Markdown file under English `docs/` falls in the range of a row. Blank lines, headings, table separator lines, and code fence marker lines need no row.
- **Proof**: each test row cites an existing test that passed in this run or has a result that is still valid under the reuse rules of the [bounded acceptance contract](#bounded-acceptance-contract). Each rationale row has a reason.

A test engine run of a plan checks the claims table. TEST covers the task diff, and finalize covers the branch diff. When a cited test has no reusable result, the engine adds that case to the selection. This is the only exception to the rule that a selection is never widened. An added case keeps the 300-second unit limit. The run record marks each row as run now or reused.

The documentation checkpoint of an unversioned documentation task runs the same check. It runs no Cargo test, so a test row passes only with a reusable result. A document edit cannot repair a row without such a result.

### Fixed Lists and Verdicts

- The input of a judgment check is a fixed list, and the review agent does not choose the items. Doc comparison takes the claims table. AUDIT and finalize review take the change scope. prose-audit takes the changed document lines of the diff.
- The agent gives a verdict for every row. A report that misses a row is a format error, neither PASS nor FAIL. It is resent to the same role under [Failure Kinds and Same-Role Recovery](#failure-kinds-and-same-role-recovery) without consuming an attempt, inside the existing format-repair budget. When the budget is spent, stop under the existing rules.
- The `gal` binary checks an AUDIT receipt against its fixed list when it places the receipt. The file table covers every file of the task diff. With `PROSE_AUDIT: required`, the table of changed line runs covers every run of consecutive changed lines of English documents. A missing, extra, or repeated item, or a `FAIL` row beside `CLEAR`, is a format error that lists every difference. A receipt that was placed earlier is not checked again. An attempt that an older binary opened has no receipt format in its manifest, so its receipt stops at the placement with an error that starts with `AUDIT receipt format predates the verdict tables`. No format repair starts, and the attempt is abandoned and opened again.
- Doc comparison also judges the proof class of a row. A behavior claim that is filed as `rationale` is FAIL.
- Findings keep stable IDs. From the second round, the review starts with the repair diff and the consumers that it affects, and it checks every unresolved finding again.

### Report Completeness and Rounds

- A report lists every mismatch at once.
- On a mismatch, pipeline and finalize do not stop for a human. They repair every mismatch in the same round and then check again. A documentation mismatch is repaired by deleting or weakening the flagged claim, never by adding a rule or a detail.
- The existing immediate stops remain, including security findings, Protected Path findings, and high and critical findings.
- A judgment check has at most three rounds and no new counter. Task-stage AUDIT uses `Review Retry Count`. Finalize judgment checks share the finalize round ledger with the tests. The ledger records the review result, and a rerun that a review triggers counts as a round even when no test is selected.
- After three rounds the work stops as `human-required`, whatever the remaining severity, and the stop lists every unresolved test and review row.
- A code change, a scope change, or a gate relaxation that needs the owner still stops.

### Carry-Forward of Verdicts

Each row keeps its verdict and the commit at which it was compared. A retry compares only the rows whose claim or code changed, or whose cited code or test changed since that commit. The `gal` binary carries the other verdicts forward, and the review agent receives only the rows that need comparison. The ban on reading earlier verdicts as finalize review input is unchanged.

For the claims rows of a finalize review:

- The review spec lists a row when its Claim, Code, or Proof text differs from the earlier record, when a file that Code names or a test file that Proof cites changed since the HEAD of the last recorded review, when the test file of a test row is unknown, or when its earlier verdict is not `PASS`. Code names a file by its path or the end of its path.
- Without a recorded review HEAD, the spec lists every row.
- The spec also lists a row whose Code names no tracked file of the reviewed HEAD, because no later change of a file can select that row.
- The reviewer returns the table `| ID | Verdict | Commit |` for the listed rows. Verdict is `PASS` or `FAIL`, and Commit is the reviewed HEAD.
- The binary replaces that table with the full table `| ID | Claim | Code | Proof | Verdict | Commit |`. It records `REVISE` and the unresolved row IDs when a row is not `PASS` or the review does not approve landing, and `PASS` otherwise.
- A review of a HEAD that has no round in the ledger opens that round only when the finalize gate records no round for that HEAD, because it runs no test command there or its selection is empty. The `gal` binary refuses any other review of such a HEAD before it places the review. Run full-mode `gal finalize-check` at that HEAD, then repeat the review.
- The `gal` binary also refuses a review that needs a new round when the ledger already holds three rounds.

### AUDIT Decision

AUDIT is not a step of every task. One decision, based on the task's `**Risk**` field, applies to every phase list, AUDIT entry, transition, convergence, handback, and recovery. AUDIT is required when any of these conditions holds:

- The task has no `**Risk**` field.
- `**Risk**` lists `security`, `data-migration`, `concurrency`, `public-api`, or any other value. `none` stands alone, and with another value it counts as unknown.
- The task Files cannot be read, or the Protected Paths cannot be read from the committed `.dev/project.md`. The Protected Paths are the union of those at the Task Base Commit and at the merge base of HEAD and the integration branch. After the task closes, the first parent of the commit note replaces the Task Base Commit. When the merge base is HEAD itself, `refs/gal/last-good` replaces it. A commit that cannot be resolved requires AUDIT.
- A task File and a Protected Path contain each other, or a task File names no directory.
- The prompt header holds `PROSE_AUDIT: required` and the task Files include `README.md` or an English `docs/` path.

Otherwise `**Risk**: none` dispatches no AUDIT. Convergence and handback receipts record the decision and its reason, so a skipped AUDIT is not missing evidence. An open AUDIT attempt can still close or be abandoned. Finalize review still reviews the whole branch. A task without AUDIT that keeps failing stops at the `Test Retry Count` ceiling.

### ORCHESTRATOR Scope

The ORCHESTRATOR dispatches, advances state, checks contract boundaries, controls rounds, and checks evidence binding. It does no semantic code review. Goal-backward verification uses TESTER and review-agent evidence without line-by-line code judgment. Correctness, architecture fit, and code quality belong to finalize review and to task-stage AUDIT when it is required. Finalize doc-sync only registers claims, and finalize review compares the new or changed claims. Finalize review never runs in the ORCHESTRATOR session. It runs only in an isolated executor chosen by the finalize dispatch order, and no in-session exception exists.

### Documentation Baseline

English `docs/` is the only documentation baseline that blocks landing and release. Plan Requirements and Acceptance do not require `docs/i18n/` to be synced. Translations are a separate batch after release. `gal translation-freshness` stays report-only, and a changed translation still passes the writing checks.

## Writing quality

Apply the neutral [writing-quality convention](../conventions/writing-quality.md)
to main replies, progress prose, specialist handbacks, and durable documents.
Checker evidence supplements semantic review. Preserve `PROSE_AUDIT: required`,
ownership, not-run, STOP semantics, machine headings, and receipt placement.
Advisory checker unavailability permits self-review with truthful status.
Required artifact checks fail closed when unavailable or when blocking findings
remain. Do not create checker-generated progress recursion or dispatch an
auditor per message.

## Named Workflow Obedience (workflow-level invariant)

When any GAL named workflow is invoked — `$gal-pipeline`, `$gal-finalize`, `$gal-status`, `$deep-planning`, `$refining-plan`, `$plan-to-prompt`, or equivalent `/gal ...` form — or when the user expresses repo-work intent (implement, plan, finalize, review, 實作, 規劃, 跑 pipeline, finalize), the active runtime MUST load and execute the corresponding `SKILL.md` before taking any action. Generic autonomous coding, batch edits, or summary responses that bypass the named workflow are a `named workflow obedience failure`. The always-on rule is rendered into `AGENTS.md` by `crates/cli/src/gal/render.rs`; this section is the workflow-contract pointer only — do not restate the rule body here.

The primary development workflow is control-plane-and-agent-driven, not dispatcher-state-driven.
Within Coding Flow, the primary work-file model is: source plans live in `.dev/plans/`, execution prompts live in `.dev/plans/` (suffix-distinguished), repo continuity lives in `.dev/state.md`, planning-stage domain reviews write back to the source plan, execution-stage specialists deliver phase results via receipts (placed into `.dev/plans/<slug>.prompt.md` by the control node for in-scope dispatches), and `/gal pipeline` synchronizes task completion summaries across all three durable surfaces at task closeout.

`/invoke` is the generic command for one bounded task through a configured executor. Its immutable route snapshot and output do not grant workflow, planning, review, or gate authority. Repository work that matches a named workflow still follows Named Workflow Obedience.
Control-plane chat, `/gal status`, `/gal whats-next`, `/gal pipeline`, and execution-stage specialists all resume from the same repo-owned execution-memory substrate: `.dev/state.md` plus the active `.dev/plans/<slug>.prompt.md`.

Cross-model verification remains the default guardrail: planning critique, testing, and review should be done by different models whenever a separate capable model is available.

## Choosing Planning Depth

Not every change needs the same amount of planning. GAL uses command choice, not a named risk tier, to decide how much review to apply.

| Situation | Recommended Flow | Architect | Notes |
| --- | --- | --- | --- |
| Obvious local fix | Direct implement, optional `golem-tester`, optional `golem-auditor` | Optional consult | Use when scope and impact are already clear |
| Scoped feature or known-cause bug | `/planning` -> optional `/refining-plan` -> `/plan-to-prompt` -> implement -> `golem-tester` -> `golem-auditor` when [required](#audit-decision) -> `/gal finalize` | Optional consult | Use when the source plan is straightforward and does not need architectural challenge |
| Structural, cross-cutting, or uncertain change | `/planning` -> `/deep-planning` -> optional `/refining-plan` -> `/plan-to-prompt` -> implement -> `golem-tester` -> `golem-auditor` when [required](#audit-decision) -> `/gal finalize` | Required in `/deep-planning` | Use when the plan touches shared structure, dependencies, public interfaces, or protected paths |

If implementation uncovers architectural uncertainty, stop and return to `/deep-planning` before continuing. After planning-stage changes, update `## Tasks` and `## Test Plan` and rerun the applicable readiness checks before regenerating the execution prompt with `/plan-to-prompt`.

## Execution Lifecycle

When a correction arrives, follow the [correct skill](../skills/correct/SKILL.md).

GAL's coding flow is expressed as write-back command phases.

| Phase | Entry Signal | Owners | Main Files / Outputs |
| --- | --- | --- | --- |
| **Draft plan** | No active plan, or an existing plan needs reset | `/planning`, `/deep-planning`, optional `/refining-plan`, `/plan-to-prompt` | `.dev/plans/<slug>.md`, `.dev/plans/<slug>.prompt.md`, `.dev/state.md` active plan row |
| **Planning reviews** | Source plan exists, buildability not yet locked | Business, design, and engineering review lanes via collaborative tools or fallback golems | `## Open Questions`, `## Tasks`, `## Review Results`, `## Test Plan` |
| **Implementation** | Tasks exist and work remains | Manual execution or `/gal pipeline` | `## Status`, `## Tasks`, `.dev/state.md` for repo continuity, `.dev/plans/<slug>.prompt.md` for mutable execution state, code changes |
| **Review-stage audits** | Implementation reached a meaningful checkpoint | `golem-tester`, `golem-auditor` when required, conditional `golem-designer` | `## Analyze`, `## Review Results`, `## Test Results` |
| **Wrap-up or landing** | Work is paused or ready to land | `/gal wrap-up`, `/gal finalize` | `### Handoff Notes`, `.dev/state.md`, active `.dev/plans/<slug>.prompt.md` |

The `Workflow:` field inside `## Status` is a **plan phase marker**, not a dispatcher-owned state machine. Readiness comes from the plan files and sections such as `## Tasks`, `## Analyze`, `## Review Results`, and `## Test Results`. Chat-oriented control-plane actions and specialist agents must both treat that prompt as the mutable task-memory file rather than resuming from provider-local chat memory.

### Pipeline Continuation Profiles

The default `legacy_interactive` profile preserves the existing v1 invocation, receipt and marker formats, process exit behavior, projection layout, and host-owned continuation. A trusted Codex capability may select the versioned `codex_stop_v1` profile. Do not infer the profile from an executor name, model, environment guess, or stale marker. The profile and guarded action contract are defined in the [`/gal-pipeline` command](../commands/gal-pipeline/SKILL.template.md#continuation-contract).

In `codex_stop_v1`, each CLI segment owns mechanical transitions until it reaches a typed action, terminal outcome, human-authority blocker, or unrecoverable evidence failure. The ORCHESTRATOR retains task-quality, boundary-widening, convergence, and goal-backward judgments. The host continues the same thread and starts each next segment from the action returned by the current gate. This does not transfer loop or phase-dispatch authority to the coordinator.

A persisted `design-defect` stop is terminal under both `legacy_interactive` and `codex_stop_v1`. The legacy receipt uses `continue_action: none`. Guarded continuation retains the bound `typed_action`, coordinator revision, and coordinator commit. Both routes stop dispatch and return to source planning. Neither route enters finalize.

### Failure Kinds and Same-Role Recovery

Three failure kinds enter triage: a format failure, an executor failure, and a semantic failure. Three results do not enter triage: a pre-dispatch refusal, an unclassified failure, and an exhausted format repair round budget. A format failure is resent to the same role, and an executor failure is dispatched again to the same role. Neither consumes a retry attempt. The format resend budget, the executor redispatch budget, and the semantic retry ceiling are independent. A receipt binding mismatch found during dispatch counts toward the executor redispatch budget. Stale evidence found by typed action validation at Resume is still refused and is not redispatched.

### Guarded Segment Lifecycle

Follow this order for every guarded entry or resume:

1. Run a fresh `gal pipeline-preflight` entry latch and require its isolated receipt to report `overall: pass`. On resume, run the latch again before accepting a checkpoint receipt or starting a provider. This entry-latch rule is defined here.
2. Recover any pending in-root projection journal. Apply idempotent recovery only when target hashes match the recorded transaction. Stop on a third-hash conflict before classifying evidence or advancing coordinator state. This journal recovery rule is defined here.
3. Validate the current typed action against its coordinator revision, commit, task, phase, attempt, and prompt binding. Reject stale, replayed, or incomplete evidence without redispatching or consuming semantic test and audit retries.
4. Start or resume exactly the segment named by that action. Keep task-quality, boundary, convergence, and final goal-backward checkpoints in the same ORCHESTRATOR thread. The coordinator persists each checkpoint. The ORCHESTRATOR supplies a fresh checkpoint-bound receipt and invokes the typed resume action.
5. Before downstream gates classify a v2 attempt, require consistent provider-session identity and provenance across the dispatch outcome, terminal attempt log, and evidence. This workflow defines that provenance rule. Require the plan, task, phase, attempt, receipt, prompt/spec, and tested commit/diff bindings defined by the [`/gal-pipeline` command](../commands/gal-pipeline/SKILL.template.md#continuation-contract). Preserve v1 evidence and its public grammar under `legacy_interactive`.
6. Project verified progress through the journal. Complete cross-file convergence only after the applicable phase gates pass.

The coordinator and gate commands own typed action, evidence, and journal mechanics. The ORCHESTRATOR owns the checkpoint decisions within its [scope](#orchestrator-scope). Review-stage duties remain independent: test, a required audit, and any required design review retain their assigned owners and cross-model independence rules.

### Interrupted Implementation Adoption

This procedure applies to the current standalone routed IMPLEMENT task after adjacent `timeout-midrun` and `no-writeback` attempts. Confirm the original writers have stopped and the worktree has no active attempt, outstanding lease, unconsumed checkpoint, or pending projection journal. Preserve the original logs and receipt. Recovery leaves the normal no-writeback gate in place.

1. Record the owner's statement, date, and source in an authorization file under `.dev/pipeline/<plan-scope-key>/`. Include `version: 1`, `scope`, `task`, `run_id`, `base_commit`, `final_commit`, `statement`, `date`, and `source`. Use `YYYY-MM-DD` for the date and full Git commit IDs for the base and final commit.
2. Record the task's base and final commit. Require the normal boundary check to pass for the complete delta. Keep product files clean at the final commit. For a same-run private executable replacement, verify the saved historical preflight with the old executable, then issue a fresh preflight receipt with the current executable. Keep the original run ID, executable generation, and receipt.
3. Run `gal pipeline-converge-check <prompt> --task <task> --prepare-implementation-recovery --authorization <file>`. Verify the executable binding on `implementation-recovery/candidate.receipt.md` under the task evidence directory. The candidate admits normal local routed TEST at the bound commit and, when the [AUDIT decision](#audit-decision) requires it, normal local routed AUDIT after TEST passes.
4. Run the normal TEST entry at that commit, and the AUDIT entry when AUDIT is required. When AUDIT runs, its spec includes the candidate, base, final commit, contract, and delta bindings. The AUDITOR must examine the committed delta and place one `Recovery Adoption: APPROVE <candidate> <base> <final> <contract> <delta>` finding in the normal CLEAR receipt. A failed phase or a failed receipt write-back blocks adoption. When AUDIT is required, a missing approval or a different binding also blocks adoption.
5. Run `gal pipeline-converge-check <prompt> --task <task> --recover-implementation --authorization <file>` and verify the executable binding on `implementation-recovery/recovery.receipt.md`. The sealed record establishes `recovered-in-conversation` for IMPLEMENT and preserves the independent TEST result and a required AUDIT result. Continue with normal convergence and handback, then resolve the interruption. Reuse valid results and keep retry history.

The owner authorizes adoption of the present committed content. Historical authorship and original product bytes remain unproven. The phase evidence records whether product changes were observed during TEST and AUDIT. Preserve branches, worktrees, pending content, and historical evidence while resuming the original pipeline. Keep the branch separate from main and leave the worktree in place.

Every guarded entry, ordinary retry, recovery, fix, evidence publication, host close, and documentation entry of one plan runs under one plan-wide operation custody. A stale custody always stops the run. GAL never deletes it only because a process disappeared. The one exception is `gal pipeline <prompt> --phase <phase> --task <T-NN> --abandon-routed <pid>-<nanos>`. That command reclaims a stale custody only when the `owner` record names a process that no longer exists, and only after it writes the abandon audit record. A custody without an `owner` record, and a custody whose owner process cannot be identified, stay in place and stop the run.

An interrupted regression or an unlaunched IMPLEMENT `--fix` round recovers only through the paired options `--recover-attempt <attempt-id>` and `--recovery-evidence <path>`. The pair needs a `codex_stop_v1` coordinator and applies only to `--phase test` or `--phase implement --fix`. The evidence file is a closed `investigation_v1` request and never runtime proof. GAL reads the original records itself under custody. A recovery is eligible only when the runtime proves that the operation never started, or that the original runtime ended a regression after it rejected the start evidence and confirmed full cleanup. The binding, revision, owner, and lineage must match exactly. Then GAL creates exactly one successor for the original lineage, retires only the matching driver envelope, and runs the operation once. Ordinary resubmission still stops. A complete nonzero exit, a live owner, a wait error, unclear cleanup, a started fix, a normally closed run, a changed prompt, a consumed lineage, a manual or design stop, and any missing or misbound record stay stopped. Investigation text grants no environment exemption, no automatic retry, and no evidence deletion. A versioned acceptance refuses regression recovery with `scope-gap: versioned recovery requires bounded successor binding`. The paired example and the refusal text are in [docs/workflows.md](../../../docs/workflows.md#controlled-recovery-of-interrupted-operations).

### Staged Write-Back Ownership

In host-subagent mode, the host subagent returns only its task-scoped staged write-back to the ORCHESTRATOR. The ORCHESTRATOR validates scope, reconciles the result, and retains gate, retry, commit, and status ownership. See the [pipeline skill](../commands/gal-pipeline/SKILL.template.md#dispatch-mode) for attempt opening, spawn, close, and PASS requirements.

Under the `thin` host mode, one implement attempt per task writes both the tests and the code under test, and the TEST entry at `Task Final Commit` is the only test verdict for non-exception tasks. Task AUDIT, when the [AUDIT decision](#audit-decision) requires it, and finalize review carry the check that each `test` criterion has tests that cover its `pass_condition`. The `strict` mode keeps per-phase dispatch.

For dispatched execution phases, write-back ownership is split between executor delivery and control-node placement. Reuse the gate and receipt definitions in the [`/gal-pipeline` command](../commands/gal-pipeline/SKILL.template.md). This section defines ownership only:

- **Gate Scope**: Binary-owned semantic write-back applies to in-scope dispatched `audit` and `test` phase combinations. Out-of-scope combinations and direct execution retain existing receipt-existence and direct placement rules.
- **Receipt Production (Executor Delivery)**: For in-scope dispatches, the specialist executor (`golem-auditor` or `golem-tester`) owns writing the complete task-scoped Markdown subsection (`### [T-NN] YYYY-MM-DD`) into the current-run receipt file (`<task>-<phase>.receipt.md`). The heading must be the first line; metadata or any other preamble before it is invalid. Dispatched in-scope executors must deliver via receipt and must not edit the execution prompt directly. Executor terminal state `completed` represents receipt delivery only, not semantic placement.
- **Semantic Placement (Control-Node Placement)**: The control node (`gal` binary dispatch runner) owns validating receipt payload structure and performing deterministic placement (semantic commit) into the execution prompt (`.dev/plans/<slug>.prompt.md`). It appends the task-scoped subsection under `## Review Results` for audit or `## Test Results` for test. The generated phase instruction names the receipt path and destination section.
- **Skip-Path & In-Conversation Write-Back**: In-conversation specialist runs, non-dispatched executions, and skip-path write-backs (e.g. skipped phases) remain ORCHESTRATOR-owned.
- **Cross-File Convergence**: The pipeline ORCHESTRATOR owns convergence between the source plan, execution prompt, and `.dev/state.md` after all phase gates pass. Guarded projection uses the in-root journal and recovery order above. Legacy projection layout remains unchanged.

### Bounded Format Recovery for Phase Payloads

Use the canonical [bounded format-recovery contract](../conventions/token-budget.md#bounded-format-recovery) for supported receipt-payload defects. When the only defect is a unique existing contiguous `Command:` / `Result:` pair missing `Evidence:`, the current write-back owner derives normalized bytes in memory from the already verified immutable receipt snapshot. Preserve the sealed original and record original and derived hashes. Run the normal validator and placement once with the held prompt lease. Do not call the document helper subprocess, edit the original receipt, acquire a second lease, or pass repair context in executor raw arguments. The orchestrator carries one invocation identity and next round through routed write-back, legacy host close, guarded host close, and guarded test/audit forwarding. Supply `--format-repair-context '{"invocation_id":"<invocation_id>","round":<n>}'` to `gal pipeline <prompt>` on an eligible payload write-back entry only. The runtime validates this context there. Missing or ambiguous evidence, a missing result, a changed verdict, or uncertain consumption stops with the exact receipt evidence. A payload repair does not create a `Deviation` row. Preserve executor output.

## Pipeline Guard Mechanization

Continuation authority is a single evidence path:

```text
coding workflow contract
        │ defines vocabulary and precedence
        ▼
gal-pipeline skill
        │ invokes the checker at convergence and before voluntary final output
        ▼
pipeline-handback-check receipt
        │ sole authority for continuation, handback, retry, stop, or finalization
        ▼
one literal continue_action, or an authorized terminal response
```

The workflow, the `gal-pipeline` skill, and `pipeline-handback-check` MUST use the same closed vocabulary. The receipt tuple is exactly `(decision, reason, voluntary_response_authorized, continue_action)`:

- `decision`: `continue`, `goal-verified`, `human-required`, `retry-ceiling`, `stop-at`, `design-defect`, `format-repair`, or `gal-defect`.
- `reason`: `none`, `security-protected-path`, `goal-gaps-blocked`, `head-drift`, `boundary-scope-decision`, `convergence-human-repair`, `prompt-size-exceeded`, `same-premise-gate-repair`, `format-repair-exhausted`, or `executor-failure`.
- `voluntary_response_authorized`: a literal boolean; it is true only for `goal-verified`, `human-required`, `retry-ceiling`, a reached, re-proven `stop-at`, `design-defect`, and `gal-defect`. A `gal-defect` decision needs one of the reasons `format-repair-exhausted` or `executor-failure`.
- `continue_action`: exactly one closed control-plane action under `decision: continue`; it is the literal `none` under every terminal decision and under `format-repair`. The forms are `/gal pipeline <prompt> from <task> [stop-at <target>]`, `run-goal-backward-verification`, `repair-stop-at-target <target>`, or `repair-stop-at-convergence <target>`. A narrative status, model judgment, runtime cutoff, interruption marker, or unchanged checker self-loop is never an action authority.

| decision | authorized | action |
| --- | --- | --- |
| `continue` | false | Execute the one closed `continue_action`. |
| `goal-verified` | true | Verify the receipt in this invocation, then enter `/gal finalize` Step 1 (path B) after the Owner Acceptance check. Return `LANDED` only with finalize evidence, else the exact stop and the `/gal finalize` resume action. A read-only terminal-reverify never chains into finalize. |
| `human-required` | true | Stop and return the receipt-backed handback. |
| `retry-ceiling` | true | Stop and return the receipt-backed handback. |
| `stop-at` | true | Stop and return the receipt-backed decision. |
| `design-defect` | true | Stop dispatch and return to source planning with the bound design-defect evidence. Do not enter finalize. |
| `format-repair` | false | The second row that may continue. Its only allowed action is `gal format-repair` inside the existing budget. |
| `gal-defect` | true | Stop and report the `gal-defect` reason with the safety state marked unknown. Do not dispatch. |

For guarded continuation, the persisted design stop remains bound to its `typed_action`, coordinator revision, and coordinator commit. Under `legacy_interactive`, the terminal receipt reports `reason: same-premise-gate-repair` and `continue_action: none`. Both profiles route to source planning without another dispatch. Neither route enters finalize. Existing security, Protected Path, boundary-scope, high or critical audit, retry-ceiling, stop-at, and goal-verified precedence remains in force. Goal-backward verification remains an ORCHESTRATOR-owned in-process action.

Typed human-required producers map to the only reasons they may emit:

| Producer | Reason | Phase | Required handback decision |
| --- | --- | --- | --- |
| `AUDITOR` | `security-protected-path` | `AUDIT` | `human-required` |
| `VERIFY` | `goal-gaps-blocked` | `VERIFY` | `human-required` |
| `PIPELINE` | `head-drift` | `CONVERGE` | `human-required` |
| `BOUNDARY` | `boundary-scope-decision` | `BOUNDARY` | `human-required` |
| `CONVERGE` | `convergence-human-repair` | `CONVERGE` | `human-required` |
| `PIPELINE` | `prompt-size-exceeded` | `CONVERGE` | `human-required` |

The cause of `prompt-size-exceeded` is an execution prompt over the runtime limit of 1048576 bytes, which `gal pipeline-converge-check` reports at a task close. The next step is that the owner shrinks the prompt.

Each `human-required` receipt is bound to exactly one `OPEN` block under `### Handoff Notes` headed `#### Human Handback — <reason>`; use the field format (including the `What to check`, `Expected result`, and `Pass/fail rule` checklist fields, all required non-empty) and single-OPEN rules in [conventions/handoff-notes.md](../conventions/handoff-notes.md). The checker ignores historical `RESOLVED` blocks when enforcing the single-OPEN rule. When the issue clears, mark that block `RESOLVED` rather than creating a second live block.

No field of a handback receipt may name an action inside the orchestrator's action space in permission grammar. `continue` is the sole live row by design, and its `continue_action` field is the only executable value; check any future vocabulary addition against this rule.

All plan-scoped evidence uses one topology. The canonical execution-prompt path is the scope root; plan receipts live under `.dev/pipeline/<plan-slug>/`, task logs live under `.dev/pipeline/<plan-slug>/<task>/`, and `resolve_receipt_path(Some(prompt), <filename>)` derives the receipt path from that root. The handback receipt binds prompt path/hash, current Git HEAD, checked/unchecked task projection, prompt-side current-task cursor, and evidence path. `Current Task` is a canonical prompt-side gate and must be cleared before final authorization; it is not duplicated in the goal record. `Workflow` is advisory prompt metadata and is not a goal-record field or binding. The closed goal-record schema is matching `prompt_path`, `prompt_sha256`, `head`, `checked_tasks`, `verdict: VERIFIED`, at least one continuous non-empty `must_have_1..N` sequence starting at 1 with no gaps or duplicates, and at least one non-empty `command`. Generic `evidence` is advisory and never counts as a must-have. Chat prose and foreign, stale, malformed, incomplete, or unbound records cannot satisfy the binding. This is a cooperative control-plane protocol: the receipt is ORCHESTRATOR-emitted durable evidence for freshness and state consistency, not cryptographic provenance against another writer with equal repository authority.

Classification precedence is fixed: reached and re-proven `stop-at`; retry ceiling; typed producer plus one valid handback; a coordinator stop of `design-defect`, `format-repair`, or `gal-defect`, which overrides only an unauthorized `continue`; incomplete or invalid state as repair `continue`; pending valid future `stop-at` as next-task `continue` with the target preserved; all tasks checked without a fresh bound goal record as `run-goal-backward-verification`; fresh checked completion with a bound `VERIFIED` goal record as `goal-verified`. An unreached `stop-at` target does not suppress retry or human-required checks. On `continue`, execute its one literal `continue_action` in the same invocation. `run-goal-backward-verification` is consumed by the ORCHESTRATOR in-process and is not a public CLI subcommand; the checker only validates freshness/state consistency and never performs semantic verification. On an authorized terminal decision, return only the receipt-backed terminal response.

Interruption is recovery-only. A runtime cutoff writes or refreshes an `Interrupted Phase` marker and a rerunnable resume marker, but it cannot authorize final output, schedule a wake-up, or replace a missing receipt. Working-hours policy is an execution scheduling exemption, not continuation authority: `/gal pipeline` remains governed by its explicit exemption, while every decision still requires the fresh checker receipt. Terra is an acceptance baseline for behavior and tests; it is not a routing policy and does not grant authority to any executor or model.

The handback judges declared scopes only: the checked and unchecked `T-NN` tasks of the execution prompt, the `finalize-review` lifecycle scope, and every scope that holds required evidence. A directory under the plan scope that no task declares is auxiliary output. It forms no task, and it fails only when it holds formal dispatch logs, GAL log headers, or host attempt manifests, with `unexpected-dispatch-scope`. Before any backend call or host OPEN, a pipeline run publishes required v2 `attempt-expected` and `route-disposition` evidence in one chain per canonical worktree, prompt, run, scope, and phase. A publication failure means no launch. Handback selects the latest required attempt of each scope and phase and requires its unique matching log and disposition. A missing newest log or scope fails and never falls back to an older success. A manual finalize without a pin uses the fixed `plan-evidence-` identity of the Git common directory, worktree, and prompt path. It creates no pin, authority, or usage operation. GAL refuses a pin or run switch beside a bound chain or required evidence. Version binding, Protected Paths, and the terminal recheck stay as they were. The reason codes and the full rules are in [docs/workflows.md](../../../docs/workflows.md#required-dispatch-evidence).

### File Ownership Rules

- `.dev/plans/<slug>.md` is the planning-stage source plan and human-readable task checklist. Planning commands and planning review lanes may update its full content. `/gal pipeline` may update task checkboxes and commit notes after a task passes implement, the task check, TEST, and a required AUDIT.
- `.dev/plans/<slug>.prompt.md` is the execution-stage work file. `## Status`, retry counters, handoff notes, task commit markers, `## Test Results`, `## Review Results`, `## Analyze`, and detailed task execution history belong here.
- `.dev/state.md` is the repo-level active-plan index and session-continuity surface. `/gal pipeline` updates it after each completed task so `/gal status` and `/gal whats-next` resume from the same place a human sees in the source plan.
- For in-scope dispatches, specialist executors write detailed phase results to current-run receipts, and the control node validates and places them into the execution prompt. Pipeline-bound test and audit receipts must begin on the first line with `### [T-NN] YYYY-MM-DD`; metadata or any other preamble before that heading is invalid. For out-of-scope, non-dispatched, or in-conversation runs, prompt updates and cross-file convergence between source plan, execution prompt, and `.dev/state.md` are owned by the pipeline orchestrator.
- If `/gal status` or `/gal whats-next` sees a live workflow phase without the expected durable markers in `.dev/plans/<slug>.prompt.md`, or sees source-plan and prompt task checkboxes disagree, treat that as missing execution write-back rather than as a cleanly completed phase.

## Planning Reviews

`/deep-planning` always activates architect review before a plan is treated as implementation-ready.

When a formal planning review needs a one-shot route, check runtime capability immediately before dispatch and call `gal dispatch-script <role> --review-role <role>` with the optional route flags. Follow the typed action. Keep each role sequential and bind the formal result to the source path and SHA-256 snapshot used for that dispatch. Reject results when the source hash is stale. Routes expire after their one dispatch and cannot be reused by another role or invocation. A `discuss` request with one-shot flags is refused and must use the returned recovery action without those flags. Unsupported capability, unused conditional routing, and timeout are stop conditions. On timeout, preserve the attempt and wait for final completion without replacement.

The formal reviewer supplies evidence under its existing role contract. Its output cannot write a planning marker or grant CLEAR. The orchestrator validates the result and applies approved planning changes. Class A, Class F, and Class H question closure remains governed by the existing authority rules.

**Planning Order Principle (single source — all three stages).** Planning progressively converges toward feasibility; it does not brainstorm and stop. Every stage follows **understand → diverge → converge**, and **never converge-first**:

1. **Understand** — read the relevant code first, depth proportional to the change (ref [`conventions/minimalism.md`](../conventions/minimalism.md) → "Understanding Precedes Minimization"). Docs are advisory; running code is decisive. Capture web/official-doc sources as URLs for later deep reading, don't inline-trace them here.
2. **Diverge** — enumerate the candidate approaches (list-only, cheap). Do not prune during enumeration.
3. **Converge** — apply the minimalism ladder ([`conventions/minimalism.md`](../conventions/minimalism.md)) to cut to the minimum correct implementation; reuse what already exists first.

Before designing around existing behavior, use [blast-radius](../skills/blast-radius/SKILL.md) to check the safety premise. Obtain missing proof or choose a design independent of an `unproven` premise. Before using a prior measurement to choose a design, use [benchmark-checklist](../skills/benchmark-checklist/SKILL.md) to check its original conditions and results.

This is **depth-scaled**: an obvious local fix collapses the loop to a quick self-check; a genuinely open/structural design space earns the full loop via `/deep-planning`. The invariant is "never converge-first" and "depth-scaled", **not** "every stage must diverge". The three planning stages (`/planning`, `/deep-planning`, `/refining-plan`) reference this principle **pointer-only**; they do not restate it.

**Minimalism runs at the converge step** (not before drafting): during the converge step above — and at every adversarial review gate — apply the minimalism ladder (ref: [`conventions/minimalism.md`](../conventions/minimalism.md)) to each proposed mechanism, abstraction, and file. Elements a rung eliminates (already-in-codebase reuse / std-lib / native-platform / installed-dep / one-line covers them) are cut before the plan is finalized. See `conventions/minimalism.md`.

**`/deep-planning` order contract — expand FIRST, converge AFTER:** the deep-planning instance of the Planning Order Principle. Phase A (expand/diverge) surfaces the full design space without pruning; Phase B (converge) applies the minimalism ladder challenge then adversarial reviews to cut back to the minimum correct implementation. Placing minimalism and adversarial reviews after expansion ensures they act on the full design surface. See `commands/deep-planning/SKILL.template.md`.

**Pointer-only hygiene:** planning commands (`/planning`, `/deep-planning`, `/refining-plan`) reference canonical convention homes (`conventions/`, `workflows/coding.md`) and do not restate rule bodies inline. When a command's SKILL body says "see X", reading X is authoritative; the SKILL body is the pointer, not the rule.

- **Architect**: always activates (mandatory) in `/deep-planning`; checks trade-offs, over-engineering, bug surface, dependency pollution, and public API risk. Applies the Degradation & Residue dimension; see `agents/golem-architect.agent.md`.
- **Steward (Step 3e)**: always activates in `/deep-planning` as a doc-structure adversarial review of the **plan document itself** (naming, structure, brand-residue, diagram sync). Scope is plan-doc only — knowledge extraction is a pipeline-closeout concern.
- **Analyst**: auto-activates when content touches business rules, pricing, permissions, notifications, onboarding, eligibility, or other customer-visible logic.
- **Designer**: auto-activates when content touches customer-facing flows, layout, states, components, or accessibility-sensitive interactions.

Each domain lane can also be invoked directly against the source plan outside of `/deep-planning` when that specialist review is needed without an architect-led deep-planning pass.

Planning-stage security concerns still sit with architect during `/deep-planning`, especially around trust boundaries, risky interfaces, and security-sensitive design decisions. `golem-auditor` does not replace that planning review; it audits the implemented branch once code exists.

Implementation-stage `AUDITOR` and `DEBUGGER` remain separate specialists. They do not replace planning review.

## Planning-Language Authority

Follow [Language Policy By Artifact](../conventions/token-budget.md#language-policy-by-artifact) for each call. Planning uses one Markdown source plan at `.dev/plans/<slug>.md`. Write narrative prose in the resolved language and keep machine anchors in English.

**Machine-anchor allowlist (keep, no rename).** In a non-English source plan, section headings, file paths, commands, code spans, task/test IDs (`T-NN` / `TP-NN`), review-verdict literals, and metadata keys stay in **English and MUST NOT be renamed** — `prompt-check` and `finalize-check` depend on them.

`/plan-to-prompt` compiles the English execution prompt directly from the source plan.

## STAGE 3.5 — Definition-of-Ready Gate (REFINE-LOCK Loop)

After `/deep-planning` and the OQ-completion gate, drafting and reviewing `## Tasks` and `## Test Plan` is **not** three linear hand-offs — it is one readiness loop that iterates to convergence before `/plan-to-prompt` may run. `/refining-plan` is an optional producer in this loop. The loop has three internal gates; REVISE or non-convergence sends it back round:

1. **A task producer** drafts `## Tasks` / `## Test Plan` / `### Engineering Review`, applying the Atomicity Rubric (a)–(e) and the quantitative split triggers in [`conventions/task-atomicity.md`](../conventions/task-atomicity.md). Tasks are behavior-sized, and every test point is executed by an agent. Checks only a human can perform go to `## Owner Acceptance`, and environment checks go to `## Preconditions`.
2. **Definition-of-Ready dual lens** (Three-Amigos; **review lens ≠ refiner**, cross-model when practical):
   - For structural, multi-file, or Protected-Path plans, dispatch Lens 1 to `golem-architect` and Lens 2 to `golem-tester` independently. Record both verdicts in `### Engineering Review`. The refiner does not approve its own task set.
   - **architect lens** — structural atomicity, blast radius, dependencies, rename+move bundling, feasibility → APPROVE / REVISE.
   - **tester lens** — every task has a minimal, reproducible, observable acceptance probe (the test **contract**, spec-layer not code, and rubric (e)'s oracle). Tighten `TP-NN` and name the evidence shape → APPROVE / REVISE. Eligible documentation tasks skip TESTER dispatch only after their documentation checkpoint passes.
   - **analyst lens (conditional)** — value lens when business rules / permissions / pricing are touched.
3. **STAGE 3.6 convergence (dual-owner)** — **STEWARD** converges documentation structure (`.dev/plans/` doc well-formed / naming / no orphan-or-duplicate / figure sync); **ORCHESTRATOR** converges `.dev` execution state (`state.md ↔ .dev/plans` agreement, lifecycle markers).

**Independent final review:** For structural, multi-file, or Protected-Path plans, follow architect review, refining, and independent adversarial review. Reuse an architect conclusion only while it remains applicable. The independent reviewer receives the original request, current candidate plan, source locations, and existing evidence in a context that does not inherit the author's conversation. The reviewer verifies the evidence itself. A blocking finding identifies the violated requirement, evidence, impact, and minimum fix. A static check is not a semantic review.

**Rollback and progress:** Route a REVISE within approved decisions to refining. Route changed design premises, shared interfaces, compatibility, existing guarantees, or undecided technical judgments to the architect for formal write-back, then refine affected parts. REJECT returns direction to the architect. The architect decides A and F questions on evidence. Only the human decides H questions. Refining cannot close an OQ, cut user scope, or substitute a default for approval. If two fixes based on the same premise fail the same gate, write down and verify that premise using existing evidence or a read-only check before another fix. If there is no new evidence or progress, retain the failure and return to the responsible authority. Never pass on a round count. This loop does not reset or extend the two-round format-repair allowance.

**Current candidate and delivery:** Before a substantive edit, remove inapplicable `ENG_REVIEW: CLEAR`. If an architecture decision is overturned, remove `ARCH_REVIEW: CLEAR` and set Architect review to `[pending]`. Preserve a blocking role's `[blocked]` state. A substantive change to approved behavior, scope, or acceptance returns Human approval to `[pending]`, and only the human can approve again. Repeat affected reviews and checks on the current candidate. State why any architecture conclusion remains applicable. A layout-only edit still requires a fresh receipt bound to the final content. Missing reviewers, timeouts, missing evidence, or non-convergence stop delivery. Old CLEAR markers and receipts cannot authorize delivery.

**Exit condition for readiness review:** dual-lens APPROVE, STAGE 3.6 documentation and state convergence, applicable verified fresh receipts, and `<!-- ENG_REVIEW: CLEAR -->` are all required. Human approval is also required before `/plan-to-prompt`.

**Depth-scaling:** an obvious local fix may collapse the loop to "rubric self-check + light convergence". Structural / multi-file / protected-path changes require the architect + tester dual sign-off. A single execution plan must stay **≤ 99 blocking tasks** — over that, split the plan (see `commands/refining-plan`).

For any producer writing `## Tasks`, understanding includes reading changed code and direct
dependencies before locking tasks. Answer the four grounding questions in
`conventions/task-quality.md` in each applicable task. Cite every statement
about existing behavior with a real `file:line`. Prove one safety fact by
running relevant existing code when that is cheap, or mark the fact
`unproven` in the task. List each removed or weakened guarantee and state how
the task keeps it or deliberately drops it. Complete task file lists,
including visibility consumers, required registries, and paths the workflow
itself writes. Assign shared concerns to one task. Declare `Baseline` only
when the TP requires current-state comparison. Reuse valid results for the
same fixed base and inputs, and execute only missing bounded units in read-only
mode. Record execution or reuse in `### Engineering Review`. Keep `Acceptance`
separate as final verification. Preserve named existing baseline failures
as the comparison set. Every task `Acceptance` and covering `TP-NN` row names its evidence
producer: the executor host, dispatched tester inputs, or a named CI job.
Route evidence those cannot produce to `## Owner Acceptance` or `## Preconditions`
before lock, and do not make acceptance depend on behavior introduced by a
later task. If two implementers given the same `Change` text could produce
different accept or reject results for the same input, the judgment is
undecided and the plan returns to `/deep-planning`. Refining does not fill the
gap. Structural plans require independently dispatched architect and tester
lenses under STAGE 3.5. Existing read-only baseline runs may inform refining.
They do not authorize feature edits, new test code, or Open Question closure.
Eligible documentation tasks skip TESTER dispatch after their documentation
checkpoint passes.

**Planning diagrams:** Use Mermaid `flowchart TD`, prose, or delete the `## Diagrams` section. Obvious local fixes may omit diagrams. The STAGE 3.6 STEWARD gate checks that any diagram is in sync with the finalized `## Tasks` scope. `gal planning-check` accepts a non-Mermaid text diagram only when `## Diagrams` contains one `<!-- diagram-format: text; owner: "..." -->` marker. An agent may add this marker only when the owner explicitly asks in chat for a non-Mermaid diagram. Quote the owner's request verbatim as the reason. Without it, non-Mermaid fences and diagram glyphs fail the `diagram-format` check. The receipt shows up to 40 characters of the owner text, followed by `...` when truncated.

The canonical atomicity anti-patterns, atomicity principle, and quantitative split triggers are the single source of truth in [`conventions/task-atomicity.md`](../conventions/task-atomicity.md); `/refining-plan` points to this convention.

OQ closure is **class-gated** — single source of truth in [`conventions/open-questions.md`](../conventions/open-questions.md): **H** (human-only authority) / **A** (architect-role, recorded rationale) / **F** (false OQ). No task producer has closure authority; all producers gate-check before writing `## Tasks`. The architect role closes A/F via `/deep-planning` or a direct `/gal architect` write-back review; **doubt → H**.

```text
PLANNING WORKFLOW
  /planning ─► .dev/plans/<slug>.md            (STAGE 1; steward light doc-naming check)
      │  (structural / protected-path → required)
      ▼
  /deep-planning ─► architect (always) · designer/analyst (conditional)   (STAGE 2)
      │  (architect CLEAR)
      ▼
  OQ-completion gate ── all OQ closed per class authority (H=human · A/F=architect role, recorded)
      │  (OQ = 0)        → fold into body, remove entries (no `[x]` breadcrumbs); see conventions/open-questions.md
      ▼
  ╔═ STAGE 3  REFINE-LOCK LOOP — ONE loop, iterate to convergence (NOT 3 linear steps) ═══╗
  ║  (1) refining drafts ## Tasks / ## Test Plan / ENG Review  (rubric (a)–(e) + triggers)║
  ║        ▼                                                                              ║
  ║  (2) Definition-of-Ready dual lens (review lens ≠ refiner):                              ║
  ║        architect = structural atomicity/blast radius   → APPROVE/REVISE               ║
  ║        tester    = minimal observable probe (contract, not code) → APPROVE/REVISE     ║
  ║        analyst (conditional) = value lens                                             ║
  ║      REVISE ─► back to (1) or stop-line to /deep-planning (jidoka)                    ║
  ║        ▼ APPROVE                                                                      ║
  ║  (3) STAGE 3.6 convergence (dual-owner):                                              ║
  ║        STEWARD = documentation structure (.dev/plans well-formed/naming/figure-sync)  ║
  ║        ORCHESTRATOR = .dev execution state (state.md ↔ .dev/plans, lifecycle)         ║
  ║      not converged ─► fix → back to (1)/(2)                                           ║
  ║        ▼                                                                              ║
  ║  EXIT (readiness review): ENG_REVIEW CLEAR ∧ dual-lens APPROVE ∧ converged(docs + .dev)║
  ╚═══════════════════════════════════════════════════════════════════════════════════════╝
      │  + human approval recorded in ## Approval
      ▼
  /plan-to-prompt ─► .dev/plans/<slug>.prompt.md (DRAFT)   (STAGE 4)
      ▼
  /gal pipeline ─► task check → implement → commit → tester → auditor when required → … → orchestrator goal-verify
```

This is **one** REFINE-LOCK loop: (1) refining, (2) dual-lens DoR, (3) STAGE 3.6 convergence are internal gates of the same phase, not three independent command stages. Route REVISE and non-convergence by the ownership rules above. The exit is the conjunction above.

## Optional Capability Preflight

Before planning, review, or specialist lanes attempt to use an optional capability, resolve its state through the five-state preflight in [optional-capabilities.md](../conventions/optional-capabilities.md).

| Workflow phase | Capabilities that may apply | Degrade behavior |
| --- | --- | --- |
| `/planning` and `/deep-planning` | optional evidence for structural context | Continue with native planning and fallback golems |
| review-stage audit | optional evidence for cross-module impact checks | Continue with standard diff-based review |
| research workflows | OpenCLI for structured external retrieval | Fall back to MCP retrieval or browser tools |

Do not treat a missing optional capability as a workflow error. Do not prompt for install or initialization unless the user explicitly asked for the capability-specific setup.

## Architectural Escalation Fence

Implementation must stop and obtain a **recorded architect review** before continuing if the work requires any of the following structural changes:

- Create or delete project files (.csproj, .sln, package.json, etc.)
- Add or remove package dependencies
- Move files across architecture layers
- Create new interfaces or abstract base classes
- Modify DI registrations or service composition
- Change public API signatures used by 2+ consumers
- Introduce new design patterns
- Modify shared/core/base classes used by 3+ consumers

These changes need an architect-reviewed plan before implementation continues. **The gate binds to the architect review itself, not to a specific command.** The standard path to that review is `/deep-planning`, but a direct `/gal architect` write-back recording an `APPROVE` verdict in the plan's `## Review Results > ### Architecture Review` (marked `<!-- ARCH_REVIEW: CLEAR -->`) satisfies it equally. A plan whose architect verdict is `Pending` or absent has **not** cleared the gate no matter how many informal consults were absorbed; conversely a plan that already carries a CLEAR architect verdict does **not** need `/deep-planning` re-run.

## Session Safety Mode

Session safety is agent-internal discipline, not a public command family.

- `golem-debugger` owns freeze-style scope control during investigations
- destructive shell operations require explicit caution and user clarity
- session safety has no public slash commands or workflow steps

## Documentation Structure (golem-steward)

`golem-steward` is the first-class agent that owns **documentation structure** (callable via `/gal steward`, roster-visible). Its charter is documentation structure only: the NDJSON structure map, code→doc drift, end-of-run knowledge extraction → `docs/`, `.dev/plans/` structural hygiene, and figure/flowchart sync.

**Three activation points (all documentation-structure framed):**

1. **planning open (adversarial)** — new plan **document** naming compliance; `.dev/plans/` has no orphan or duplicate plan documents; plan prose free of brand/name residue.
2. **refining end (adversarial)** — source-plan document is well-formed, `.dev/plans/` naming is compliant, `## Diagrams` in sync with finalized `## Tasks`, figures/flowcharts are in sync. (`.dev/state.md` ↔ `.dev/plans` three-surface convergence is ORCHESTRATOR's.)
3. **pipeline closeout** — code→doc drift, structure-map update, and end-of-run knowledge extraction → durable layer (`README.md` + `docs/`); then re-index `.dev/project.md`.

**Charter boundary (no double-ownership):**

- **STEWARD = documentation structure**: structure map, doc drift, knowledge extraction → `docs/`, `.dev/plans/` structural hygiene, figure sync.
- **ORCHESTRATOR = execution state + lifecycle**: `.dev/state.md` ↔ `.dev/plans` three-surface convergence, task closeout, and plan lifecycle (ABSORBED / delete). Steward does NOT converge `.dev` execution state.

## Protected Paths

Each repo's `.dev/project.md` contains a `## Protected Paths` section listing architecture-critical files. Touching any protected path requires a **recorded architect review** before implementation continues — an `APPROVE` verdict in the plan's `## Review Results > ### Architecture Review`, marked `<!-- ARCH_REVIEW: CLEAR -->`. `/deep-planning` is the standard path to that review; a direct `/gal architect` write-back is equally valid. **The gate is the architect verdict, not the `/deep-planning` command** — a plan that already carries a CLEAR architect verdict passes without re-running `/deep-planning`, and a plan whose architect review is still `Pending` is not cleared by informal consults alone.

## Plan Lifecycle: Transient Task Memory

Plans are temporary work files, not permanent records. `.dev/plans/` is a staging area.

### Lifecycle

1. **`/planning` creates the source plan** → `.dev/plans/<type>-<slug>.md`
2. **`/deep-planning` refines the source plan when needed** → keeps scope and rationale review-ready
3. **A task producer writes the implementation contract into the single source plan** → `## Tasks`, `## Test Plan`, `## Review Results > ### Engineering Review`; `/refining-plan` is optional.
4. **`/plan-to-prompt` creates or refreshes the execution prompt from that reviewed, human-approved source plan** → `.dev/plans/<type>-<slug>.prompt.md`
5. **The execution prompt self-tracks progress** → `## Status` carries phase markers, step, deviations, and decisions
6. **Implementation updates prompt progress** during execution while the task is in flight
7. **Testing and review write results** → execution prompt `## Test Results`, `## Review Results`, `## Analyze`
8. **Pipeline task closeout converges state** → source plan task checkbox and commit note, execution prompt status/task summary, and `.dev/state.md` session continuity all agree before the next task starts
9. **Verification confirms the goal** → extracts knowledge to `docs/`, marks the plan ready for closure
10. **Plan is deleted after lifecycle closure** → task memory returns to zero, no orphaned state

### Plan Filename Convention

```text
.dev/plans/<type>-<slug>.md
.dev/plans/<type>-<slug>.prompt.md
.dev/plans/<type>-<slug>.claims.md
```

The claims file exists only for a plan that changes documentation claims. See the [claims table](#claims-table-and-claims-check).

Type prefixes: `feat-`, `fix-`, `refactor-`, `sec-`, `perf-`, `infra-`, `release-`

### Safety Rules

- **Never delete a plan before verification and handoff are complete** — the plan is the spec; early deletion breaks review, QA, and resumption.
- **Plan is pipeline, docs/ is sink** — valuable knowledge flows from the plan into long-lived docs. The plan itself is disposable only after that extraction.

### Release-Plan Type (`release-<slug>`)

A `release-` plan is a first-class plan type, not a phase of `finalize` or `pipeline`.

**Lifecycle:**
1. **`/gal releaser`** (consult, isolated) — reads project context, researches APIs/CICD tools, designs a release/devops flow, emits design advice. Does not write files. Does not execute.
2. **`/planning release-<slug>`** — materializes the design advice into a `release-<slug>.md` source plan with `## Tasks`.
3. **Normal pipeline** (`/gal pipeline`) — `golem-implementer` / `golem-tester` / `golem-auditor` execute the plan atomically.
4. **`/gal finalize`** — lands and closes the release plan like any other plan.

**Boundaries:**
- `golem-releaser` is **consult-only** (tools: `read`/`search`/`web`). It never edits files, never commits, and never executes commands.
- `release-` is a plan type — not a `Phase` enum variant, not a pipeline phase, and not a step inside `/gal finalize`. Finalize's Sequence 2 is doc-sync only.
- Release execution (version bump, artifact build, publish) is standard implementer work driven by the `release-` plan's `## Tasks`.

## State File Role

`.dev/state.md` is a **global index + per-plan session continuity** file, not a per-task tracker.

| Responsibility | Where |
| --- | --- |
| Per-task phase marker, step progress, deviations | **Execution prompt** `## Status` |
| Human-readable task completion checklist | **Source plan** `## Tasks`, synchronized by `/gal pipeline` closeout |
| Active plans index (which branches have active plans) | **state.md** |
| Repo-level blockers, cross-plan decisions | **state.md** |
| Session continuity (one row per active plan: last session, stopped at, next step, context) | **state.md**, refreshed by `/gal pipeline` after each task |

## Usage Accounting

Usage accounting follows [`conventions/usage-accounting.md`](../conventions/usage-accounting.md). At the workflow level, these rules apply:

- Capture is automatic after each attempt terminal path. Explicit collection binds a session only through an explicit binding file.
- Factual usage records are append-only. An assessment classifies recorded usage and never rewrites a factual record, a receipt, or a goal verification result.
- Account quota describes shared capacity. Quota never becomes a task cost.
- Goal verification stays in the orchestrator process. Usage commands never dispatch it.

## Context Handoff

Before switching worktrees or ending a session:

1. Compress key context into the plan's `## Status > ### Handoff Notes`
2. Update the matching `.dev/state.md` `## Session Continuity` row for that plan
3. Commit changes to the current branch

Before pausing work, switching providers, or switching machines, run `/gal wrap-up` so the active `.dev/plans/<slug>.prompt.md` and `.dev/state.md` become the authoritative handoff package. Resumption must come from those repo files, not from provider-local transcript memory.

This is manually triggered — the AI does not know when you're switching context unless you record it.

**Provider-Memory Harvest inlet.** This wrap-up-time handoff is the **sole** intake boundary for provider-memory harvest — see `conventions/token-budget.md` → Provider-Memory Harvest for the canonical opt-in, redaction, and approval contract. No other command or lifecycle stage acquires provider memory.

## Direct Agent Invocation

### Role Invocability Matrix

Two user-facing classes: **Directly callable** and **Orchestrated-only**.

| Role | Class | Notes |
| --- | --- | --- |
| **architect** | Directly callable | `MODE: direct`; isolated default or in-context via standalone command with `discuss` argument |
| **analyst** | Directly callable | `MODE: direct`; auto-activates in `/deep-planning` for business-rule content; dual-mode |
| **designer** | Directly callable | `MODE: direct`; auto-activates in `/deep-planning` for UX/UI content; dual-mode |
| **releaser** | Directly callable | `MODE: direct`; planning-stage release-flow designer; isolated default or in-context via standalone command with `discuss` argument; emits design advice, does not execute |
| **debugger** | Directly callable | `MODE: direct`; isolated only — no `discuss` support; always directly callable |
| **steward** | Directly callable | `MODE: direct`; isolated only — no `discuss` support; callable via `/gal steward` |
| **implementer** | **Orchestrated-only** | Only via `/gal pipeline` (pipeline-phase context); bare call → `COMMAND: error` |
| **tester** | **Orchestrated-only** | Only via `/gal pipeline` (pipeline-phase context); bare call → `COMMAND: error` |
| **auditor** | **Orchestrated-only** | Via `/gal pipeline` (task audit) or `/gal finalize` (whole-branch audit); bare call → `COMMAND: error` |
| **researcher** | **Orchestrated-only** | Only via `/gal research` or `/gal deep-research`; bare call → `COMMAND: error` |

### Consult Dual-Mode

Four of the six specialist roles (architect, analyst, designer, releaser) have standalone commands that accept `discuss` and can run in two conversation modes. Debugger has no standalone command, and steward's standalone command is isolated-only:

| Mode | Trigger | What happens | Response label |
| --- | --- | --- | --- |
| **Isolated** (default) | `/gal <role>` | Native subagent runs role in isolation; only verdict/summary returns to main context | `[<role> · isolated]` |
| **In-context** | Standalone role command with `discuss` argument | The standalone role command dispatches through `gal consult-script <role>` and loads role instructions into the current conversation. | `[<role> · in-context]` |

**Hot-join**: the isolated verdict is already in the transcript, so in-context mode continues from there without re-running the role from scratch.

### Invocation Table

| Type | Allowed | Examples |
| --- | --- | --- |
| **Directly callable — isolated** | Yes — read-only advice, no phase transition | `/gal architect`, `/gal analyst`, `/gal designer`, `/gal releaser`, `/gal debugger`, `/gal steward` |
| **Directly callable — in-context (discuss)** | Yes, four roles only — loads activation-core into main context | Claude Code: `/<role> discuss`; plugin mode: `/gal:<role> discuss`; Codex: `$<role> discuss` |
| **Orchestrated-only** | No — bare call → `COMMAND: error` | `implementer`, `tester`, `auditor`, `researcher` (only reachable via pipeline / finalize / research commands) |

Direct-call output is advice unless the named agent's contract explicitly includes formal write-back for that specialist stage.

## Model Roles and Per-Phase Assignment

Define roles by **what they do**, not by which model they are. When you switch AI tools, update `config.json#executorRouting` (machine-read dispatch) and the mapping section below (human reference).

Default principle: formal cross-checks should use a different model from the one that authored the work file whenever practical.

### Roles

| Role | Purpose | Key Trait |
| --- | --- | --- |
| ARCHITECT | Adversarial plan review — trade-offs, over-engineering, bugs | Critical thinking, minimalism, direct communication |
| ANALYST | Business logic review — ROI, domain correctness, user impact | Commercial awareness, domain expertise |
| DESIGNER | Review visual design, UX flow, accessibility, and design-system consistency | Experience design judgment, user empathy |
| RESEARCHER | Investigate unknowns, synthesize findings, cross-review sources, and prepare research outputs for independent verification | Evidence gathering, source attribution, synthesis |
| CODER | Write implementation code following a plan | Code generation, refactoring |
| TESTER | Write tests from plan spec + public API only | Spec-driven, usually basic unit/integration coverage |
| AUDITOR | Audit code for deep performance, security, and other high-confidence risks | Higher-level critical eye, different perspective |

### Routing Rules

1. **Planning review should be a different-model check** — the model that critiques a plan should differ from the one that drafted it whenever practical.
2. **CODER and TESTER should differ when practical** — dispatch isolation provides independent verification, while a different model strengthens it
3. **AUDITOR should differ from CODER** — fresh perspective catches blind spots
4. **AUDITOR should also differ from TESTER when practical** — audit is a higher-level check than test generation
5. **DESIGNER should differ from CODER when used as a formal review lane** — keep experience review independent from implementation
6. **RESEARCHER's reference verification should differ from the research author when practical** — the three parallel isolated workers already provide independent verification, while a different model strengthens it further
7. When switching tools, update `config.json#executorRouting` (machine-read) and any personal planning notes

### Planning Review Rules

`/deep-planning` is the default architect-reviewed planning pass before prompt generation.

| Review Lane | When Included | Verdict Required? |
| --- | --- | --- |
| **ARCHITECT** | Every `/deep-planning` pass | Yes — review required before `/plan-to-prompt` |
| **ANALYST** | Business rules, pricing, permissions, customer-visible logic | Yes — when included |
| **DESIGNER** | Customer-facing flows, layout, states, component systems, accessibility-sensitive work | Yes — when included |

Implementation-stage `AUDITOR` and `DEBUGGER` remain separate specialists. They do not replace planning review.

### Typical Workflow (Single Developer)

```text
1. `/planning` or `/deep-planning` → Use a frontier-class model (interactive or async) to produce the initial plan
2. Plan reviews → Use different models for architect, design, or business critiques when practical
3. IMPLEMENT → Use a standard coding agent — follow the approved plan
4. TEST → Prefer a different model when practical (isolated dispatch provides baseline independence) — feed it plan + public interfaces only; this is usually basic unit/integration coverage
5. AUDIT → Prefer a different model again when practical — deep performance and security; this should be a higher-level check than TEST
6. VERIFY → Validate applicable results, fill coverage gaps, and confirm all plan items are implemented
```

Research workflow note: `/gal research` and `/gal deep-research` have their own VERIFY state for citation checking. Research independence rests on RESEARCH, SYNTHESIZE, and CROSS-REVIEW each running across three parallel isolated workers, blind to one another. Using a different model from the research author for the VERIFY pass strengthens that isolation further, but is not the only source of independent verification.

### Per-Phase Rules

- **The planning author and architect should differ when practical** — cross-check the plan before implementation
- **The planning author and designer should differ when designer is a formal review lane** — keep design critique independent from plan authorship
- **Implementer and tester should differ when practical** — dispatch isolation provides baseline independence, while a different model strengthens verification
- **Auditor should differ from implementer** — fresh perspective
- **Auditor should also differ from tester when practical** — audit should be higher-level than test generation
- **Auditor model tier ≥ implementer model tier** — the auditor must be at least as capable
- **Auditor model tier ≥ tester model tier** — audit should be at least as capable as test generation and usually stronger

### Checking-Role Triangle

Checking responsibilities form a triangle, with documentation lifecycle support:

- **ORCHESTRATOR** — task check, dispatch, return-versus-plan reconciliation, **end-of-run goal-backward verification**, and plan lifecycle (ABSORBED / delete). Goal-backward verification always runs in-process; it is never dispatched.
- **TESTER** — isolated subagent that runs the task's planned tests against the committed implementation; it does not see the CODER or AUDITOR return.
- **AUDITOR** — isolated subagent that independently audits **within a single task** when the [AUDIT decision](#audit-decision) requires it: correctness, architecture fit, code quality, deep performance, and security. It does not see the CODER or TESTER return and does not own goal, cross-task, or lifecycle decisions.
- **STEWARD** — documentation structure: end-of-run knowledge extraction → `docs/`, doc drift, structural hygiene.

Every dispatch spec is assembled from the plan task and the phase's own agent contract, never from another role's return, handoff, or receipt.

```text
══════════════════════════════════════════════════════════════════════
  ORCHESTRATOR              TESTER                   AUDITOR
  task check + reconcile    isolated task tests       audit of one task when
  + goal-backward +         (does not see coder      required (does not see
  lifecycle                 or auditor return)       other returns)
══════════════════════════════════════════════════════════════════════
  STEWARD: documentation structure (knowledge extraction → docs/,
  doc drift, structural hygiene)

per task T-NN:
  ORCHESTRATOR ── 2b task check → dispatch implement → CODER
       │ reconcile CODER return against the PLAN
       ▼
  ORCHESTRATOR ── 2d implementation commit + dispatch test → TESTER
       │ reconcile TESTER return against the PLAN
       ▼
  TESTER ── 2e task tests (isolated subagent)
       ▼
  AUDITOR ── 2f single-task audit when required (isolated subagent)
       │ BLOCKING/security/protected → fix or STOP
       │ format or executor failure → same role again, no attempt
       ▼
  ORCHESTRATOR ── reconcile audit return + 2g converge   ↺ next task
       │ (all tasks done)
       ▼
  ORCHESTRATOR ── end-of-run goal-backward verification
       │   does the whole result actually achieve the plan GOAL? (task done ≠ goal met)
       │   VERIFIED → continue │ GAPS_FOUND / BLOCKED → STOP
       ▼
  ORCHESTRATOR ── lifecycle: mark ABSORBED + delete plan files (post-finalize)
```

For differential tasks or unversioned legacy prompts, the TESTER uses an independent probe when required by the TP and runs the unchanged test and command in isolated checkouts at `Task Base Commit` and `Task Final Commit`. The receipt records exactly one kind: `red-proof: assertion` or `red-proof: missing-symbol`. Use `assertion` when the base run reaches and fails the intended assertion and the final run passes. Use `missing-symbol` only when all of these conditions hold: the task declares its new public symbols on the `Change` line of its `**Change**` block, one symbol per backtick span, with each path containing at least the symbol name. `A::B|C` shorthand does not declare `C`. Declarations are items (types, traits, functions, methods, associated items, consts, statics, modules, or enum variants), never fields. The intended assertion uses at least one declared symbol. Every base diagnostic is in the name-resolution class below and maps to a declared symbol by the match rule below. Base has no other error. And the same unchanged test and command pass at final and reach the intended assertion. The name-resolution class is limited to Rust `E0412` (type not found), `E0425` (value or function not found), `E0432` (unresolved import), `E0433` (unresolved path), and `E0599` only when a method, associated item, or enum variant is added to an existing type. Other toolchains may use the equivalent name, export, or member not-found diagnostic. Quote its original text in the receipt. Missing-field diagnostics never qualify, including Rust `E0560` and `E0609`. Type mismatch, borrow, trait-bound, and all other errors never qualify. For each base diagnostic, the receipt lists its code or error class, the symbol it names, and the matched declared symbol. A diagnostic matches when its unresolved name equals the last segment of a declared path. If the diagnostic prints a path, the shorter of the printed and declared paths must equal the trailing segments of the longer. Any base diagnostic that does not match these rules makes the whole run not red-proof. Setup failures, zero selected tests, and environment failures remain not red-proof. A test whose intended assertion targets only existing behavior must use `assertion`. Keep both commit hashes, command, test path and content hash, assertion, and outcomes in the receipt. For document-only tasks, record why red-proof does not apply and keep document inspection evidence distinct. Inspection does not claim new red/green execution. This evidence rule leaves the 2c cursor setup and 2e TESTER ordering unchanged.

**Documentation verification.** Versioned tasks use the bounded acceptance path, including trusted non-Cargo commands, in both continuation profiles. The following checkpoint route applies to unversioned prompts. Before TEST regression, dispatch, or retry, both continuation profiles and direct TEST entry use the same declaration, trusted config, and committed-history checks. Eligible tasks emit an orchestrator documentation action. The orchestrator runs every selected command for every covered check and submits the bound checkpoint receipt. Evidence includes the run, task, plan contract, task base and final commit, revision, command arguments, exit code, output, and output hash. The checkpoint also runs the [claims check](#claims-table-and-claims-check). A verified checkpoint advances without regression or TESTER dispatch, to AUDIT when the [AUDIT decision](#audit-decision) requires it and otherwise to convergence. Missing, failed, stale, foreign, or replayed evidence cannot advance. Failed checks retain evidence and remain at documentation verification. Converge, handback, terminal reverify, and goal verification recheck accepted evidence. Ambiguous history, behavior changes, changed config, or unproven workflow write-back keep full verification. Only a selector-confirmed documentation task skips program regressions and TESTER, and a Markdown extension alone grants no exemption. Report capture records evidence and grants no workflow authority.

**Task verification order.** The implementer builds the behavior, then fills uncovered TP checks. At TEST entry the orchestrator selects the declared acceptance units and reuses applicable immutable results. It runs only missing or invalid units within the bounded acceptance contract. Package-wide coverage is selected only when required by the affected behavior. A failed or unfinished necessary result blocks continuation and requires investigation. TEST and AUDIT cite the original argv, tested commit, output, exit code, duration, and reuse status. Use `NotRun` for missing evidence, not for valid execution owned by another role. Timing alone does not establish correctness.

**Verification Map cells.** A pipe inside a Verification Map cell belongs to the cell only when an odd number of consecutive backslashes precedes it. An even count ends the cell. The parser removes only the outer border pipes and outer whitespace and keeps every other byte of the cell. A row still needs six nonempty columns, a known task and layer, a unique task and layer pair, and required coverage. Proof Commands never run. Only the Map declaration uses this rule, and other Markdown tables keep their parsing.

When differential evidence needs a new probe, the TESTER writes the canonical probe under `.dev/pipeline/<plan-slug>/<task>/red-proof/`, outside both checkouts, and uses declared public entries or existing public APIs to assert observable behavior. It may use public input and output fields present at base, but not private structure or fields added by the task. Both checkouts share a target directory. After the writer stops, GAL removes registered worktrees under that red-proof directory on success or failure, retaining the probe and receipt. If writer state or cleanup is unconfirmed, record the path, cause, and recovery action and do not pass until cleanup is safe. Plain `no-routing` creates no checkout.

For a first routed TEST ending `timeout-midrun` or `workdir-changed`, only `legacy_interactive` can use one host-subagent TEST fallback. Confirm the writer stopped, repair the workdir when needed, confirm a clean workdir and matching task and HEAD, and verify the pinned host identity and capability. Resolve any open repair handoff first and keep the pin. Record `Verification Independence: DEGRADED_HOST_SUBAGENT`. An explicit PASS, complete host evidence, and successful cleanup are required before AUDIT. Failed dispatch or insufficient evidence goes to the owner without another host TEST. A completed assertion failure follows the normal fix flow. Guarded `codex_stop_v1` uses Human Handback and never automatically degrades. Closeout checks the original terminal state and completed host evidence against the same run, host, and final SHA, then reports `degraded_phase: task=<id> phase=test reason=<state>`.

At TEST entry, accept final SHA drift only when the recorded commit is an ancestor of HEAD, the task Files list is nonempty, and neither side of any changed or renamed path matches it. Update the recorded final SHA and add one Deviation. Otherwise reject drift. AUDIT applies the evidence identity rule. If input coverage of every unit in the range is established and evidence identity is unchanged, AUDIT accepts the original result, updates `Task Final Commit`, and records one Deviation. Otherwise, AUDIT fails and lists each unit and its reason.

**Verify-independence policy.** End-of-run goal-backward verification is **ORCHESTRATOR-owned and always in-process**. In explicit host-subagent mode, phase work records `Verification Independence: DEGRADED_HOST_SUBAGENT`. TESTER and AUDITOR remain scoped to their assigned task and contract, and receive no other role's return, handoff, or receipt. See the Dispatch Mode contract in the [pipeline skill](../commands/gal-pipeline/SKILL.template.md#dispatch-mode).

The checklist's "naming conventions" item is governed by the project-wide naming authority — `conventions/naming.md` (full term registry in `docs/glossary.md`): reserved words (bare `agent` = golem agent, `model` = LLM), qualified overloaded terms, no generic bucket names, and provenance discipline (plan-task IDs and migration narration only under `.dev/**`). The naming gate enforces provenance + retired terms at pre-commit and pipeline closeout.

> **Executor routing**: machine-read per-role CLI assignment lives in `config.json#executorRouting`. See [docs/configuration.md — Executor Routing](../../../docs/configuration.md#executor-routing-executorrouting) for the `executorRouting` subtree shape to paste into `config.json`.

## Plan Finalization (`/gal finalize`)

Normal `/gal pipeline` lands a verified plan with no second routine approval. After end-of-run goal-backward verification (VERIFIED) yields a fresh `goal-verified` receipt, the orchestrator runs `/gal finalize` as the last node (path B). Standalone `/gal finalize` stays the explicit entry and the recovery command (path A). Human acceptance is separate from landing authority: before substantive finalize work, outstanding `## Owner Acceptance` rows are shown verbatim and finalize stops with `Interrupted Phase — finalize / ACCEPTANCE`. No section, or no outstanding row, needs no approval. Explicit owner acceptance or waiver of every outstanding row, recorded in `#### Owner Acceptance Evidence`, permits continuation. Pipeline startup is never acceptance evidence. Before the first task, the pipeline stops when a `## Preconditions` check does not match its expected result. `/gal finalize` is the gated, interruptible/resumable **completion command** that takes a verified plan the rest of the way: one top-down four-layer review, dispatched once through the Sequence 1 dispatch order, with no in-process fallback → doc-sync → (on a worktree/feature branch) merge-to-main + teardown → bounded `.dev/state.md` write + a distinct post-write hygiene-only receipt → lifecycle close → last-good tag. This is the canonical flowchart. `docs/workflows.md` and `README.md` link here rather than redrawing it. Finalize uses the [bounded format-recovery contract](../conventions/token-budget.md#bounded-format-recovery) at one point only. At the step 5b hygiene-only gate, a `finalize-review-shape` row may be `format` for a `table-shape` repair of the execution prompt. Full mode has no catalog entry, so every failed full-mode row is `owner`. The contract's two-round budget, owner-refusal rule, fresh gate receipts, and custody limits apply. Recovery never grants approval or alters finalize entry conditions.

```text
/gal pipeline ──► all tasks [x] + ORCHESTRATOR goal-backward VERIFIED + fresh verified handback receipt  (terminal-reverify stops here, never chains)
      │ path B (same invocation)                 path A: owner's own finalize request ──┐
      ▼                                                                                   ▼
/gal finalize  entry condition: pipeline-handback-check receipt carries decision: goal-verified ∧ voluntary_response_authorized: true (two fields only, never head-compared; a stored receipt, status line, or prior final response never starts finalize)
      ▼
Owner Acceptance check (## Owner Acceptance + #### Owner Acceptance Evidence; before any substantive work)
  no table / no rows / every row accepted or waived → continue, no approval prompt
  any row outstanding → show rows verbatim, `Interrupted Phase — finalize / ACCEPTANCE`, STOP, resume with `/gal finalize`
      ▼
  normalize both bounded indexes under [the shared hygiene convention](../conventions/token-budget.md#dev-findings-hygiene-and-integrity) before the full-mode gate; report completed repair/restoration and any `Hygiene debt:` line
  full-mode `gal finalize-check` receipt — includes project-md-bound and state-bound; bounded-index hygiene rows may be advisory, while failed or not-run rows remain blocking:
    authoritative-command · naming-gate · sync-idempotency · finalize-mode · project-source-doc-existence · project-md-bound ·
    state-bound · contract-roster-parity · doc-link-resolution · working-tree-clean
      │ miss → HARD-BLOCK. Full mode has no catalog entry, so every failed row is `owner` and follows Finalize Failure Recovery below
      ▼
  1. Sequence 1 — top-down zero-trust review (whole branch, once): `gal pipeline <prompt> --phase finalize-review`, executor chosen by the dispatch order below
       dispatch order: invalid AUDITOR route → STOP. Host-subagent pin naming a host → host subagent, `Review Independence: DEGRADED_HOST_SUBAGENT`, even when a valid route exists. Valid AUDITOR route → routed, `Review Independence: full`. Neither holds → `gal pipeline --phase finalize-review` exits non-zero and runs no review. Any other failure → STOP + `Interrupted Phase — finalize / REVIEW`, no fallback
       host-subagent forms: open `gal pipeline <prompt> --phase finalize-review --dispatch host-subagent`, close `--close <attempt-id> --session <session-ref>`, abandon `--abandon <attempt-id>`
       four layers per requirement: L1 Truths (diff hunk + test name, or hunk + manual-probe output when every Test Plan row is Type manual)
         · L2 Files (path + non-stub proof) · L3 Wiring (cross-task seams, claims rows, scope drift) · L4 Trust boundaries (one STRIDE row per new input/write/exec/path/call)
       each L4 cell carries outer PASS/FAIL/N/A plus single-line JSON with exactly new-trust-boundaries and guard-preservation; each object has result (pass/not-applicable), nonempty reason, and nonempty unique repository-relative path:positive-line evidence. Both inner results must be not-applicable for outer N/A; outer FAIL remains a failure.
       write-back: `### Finalize Review <date>`, a `Requirement × L1 | L2 | L3 | L4` table, findings with severity + blocking: yes|no, one `Review Independence:` line
         cell grammar: each cell is `PASS — <evidence>` | `FAIL — <evidence>` | `N/A — <reason>`, text after the separator never empty, L1 never `N/A`, no row all-`N/A`
       ORCHESTRATOR is NOT a review owner (it owns entry, dispatch, doc-sync, Git, lifecycle, and final close)
       any empty cell → reviewer failure: re-run Sequence 1, no implementer dispatched
       REVISE → fix (implementer) → re-review clean → commit on branch
      ▼
  2. doc-sync (in-process, orchestrator under the STEWARD contract, registers claims only): STEWARD → durable layer (README.md + docs/ excl. plans/+research/); then re-index .dev/project.md; re-run full-mode `gal finalize-check`, whose read-only `sync-idempotency` row renders both adapters twice in memory (byte-identical ×2); drifted>0 → `gal render-adapters`, then re-check
      ▼
  3. recheck accepted targets (material change → renewed acceptance of the affected rows, STOP) → (worktree/branch) merge into main — plain `git merge` (no squash / ff-only / rebase); apply [bounded-index conflict rules](../conventions/token-budget.md#dev-findings-hygiene-and-integrity), leaving unrelated unmerged paths untouched; each unresolved place is reported as `<file>:<first>-<last>` with its section, row key, and base, ours, and theirs text; a root adapter still over 32,768 B after one repair and re-render is an integrity stop
      Exception: a `worktree-detached` landing runs `git update-ref` as a guarded fast-forward of the integration branch instead of plain `git merge`.
      ▼
  4. (worktree/branch) teardown — plain git; already-on-main: the accepted-target recheck runs before teardown/deletion (`git worktree remove` + `git branch -d`); a `worktree-detached` teardown skips `git branch -d` and runs `jj workspace forget <name>` for a jj workspace after the removal; cross-runtime
      ▼
  5a. bounded state write — remove exact-predicate legacy comments from .dev/state.md; upsert + trim ## Recent Close-outs to <=2 rows (Landing = durable-layer commit); upsert every `blocking: no` finding from `### Finalize Review <date>` into ## Follow-ups, newest first, then moving rows beyond 5 to `.dev/research/follow-up-backlog.md` per `conventions/token-budget.md`
      ▼
  5b. post-write hygiene-only receipt (`gal finalize-check --hygiene-only`, distinct default path) — universal rows `project-source-doc-existence`, `state-bound`, `durable-layer-commit`, `finalize-review-shape`, plus `contract-roster-parity`/`doc-link-resolution` when applicable, ending with `working-tree-clean`; every applicable row is `pass`, except that bounded-index rows may be `advisory`
      │ fail → STOP and keep plan files. When every failed row is `format`, run one `gal format-repair` call, record `git rev-parse HEAD`, and rerun hygiene-only with the same `--durable-commit`. Accept only `overall: pass`, a passing `working-tree-clean` row, and an unchanged HEAD. For an `owner` row, report the receipt, quote the row summary, and give the bounded format-recovery contract's exact next action.
      ▼
  5c. lifecycle close — ORCHESTRATOR: ABSORBED + delete plan files and the claims table [gated on durable-layer commit AND hygiene-only receipt pass]
      ▼
  6. `git update-ref refs/gal/last-good <landing-commit>` — advance the canonical known-good ref; non-fatal if it fails
```

**Provider-Memory Harvest at finalize.** Step 2 (doc-sync) is pointer-only: STEWARD may consider provider-memory candidates already approved in the plan's `### Handoff Notes` (see Context Handoff above), but finalize performs no provider acquisition of its own. Approval is never itself promotion evidence — promotion still requires the same verified-root-cause-plus-credible-recurrence gate as any other task-to-project promotion (`conventions/token-budget.md`); a gate miss omits the candidate without blocking finalize.

### Zero-Trust Gates (mechanized — finalize trusts evidence, not self-reports)

finalize re-establishes facts rather than trusting recorded claims. Six gates carry this, mirrored in the `gal-finalize` SKILL:

1. **Entry condition = a bound start, plus two fields off the pipeline's handback receipt, then the Owner Acceptance check and the repo-level row inventory — never the prompt's recorded `VERIFIED`, and never the receipt alone.** Path A is the owner's own finalize request. Path B is normal pipeline completion with a receipt produced and verified in that same invocation. The receipt half of Step 1 reads only `decision: goal-verified` and `voluntary_response_authorized: true` from `.dev/pipeline/<plan-slug>/pipeline-handback-check.receipt.md`, and never compares its `head` to current HEAD; that receipt half is necessary but not sufficient, because finalize is never started from a stored receipt, status line, or prior pipeline final response alone. Normalize both bounded indexes under `conventions/token-budget.md` before the gate. The full-mode receipt includes `project-md-bound` and `state-bound`; bounded-index findings may be `advisory`, while every failed or not-run gate remains blocking. Run every gate through the guarded-entry executable and verify each stored pass receipt with `doctor --verify-receipt <path> --expect-scope <scope>` before consuming it. Follow [self-bootstrap](../conventions/self-bootstrap.md) for immutable worktree generations, coordinator binding, and package-manager ownership.
2. **No recorded verdict is a review input.** Sequence 1's forbidden inputs are every receipt under `.dev/pipeline/<plan-slug>/`, every verdict line in `## Test Results` and `## Review Results`, `## Status`, and the verdict lines of `### Handoff Notes` — the Step 1 entry-signal receipt is read before Sequence 1 begins and is not itself an input to the review. The reviewer derives every must-have itself from the plan's `## Goal`, `## Requirements`, `## Success Criteria`, `## Test Plan`, the branch diff, the working tree, and one live authoritative-command run. `finalize-review-shape` mechanizes the resulting write-back's shape — row count, cell grammar, the `Review Independence:` line, and L1 test-name resolution — at the post-write hygiene-only receipt, not at Sequence 1 itself.
3. **doc-sync is mandatory, never skipped for "drift risk".** The read-only `sync-idempotency` row in `gal finalize-check` renders both adapters twice in memory and asserts determinism without writing. doc-sync lands durable knowledge, then re-indexes `.dev/project.md`, then re-runs full-mode `gal finalize-check` so the row reflects the reindexed content. When that row reports `drifted>0`, `gal render-adapters` regenerates the on-disk adapters before a fresh re-check. A non-deterministic render → STOP. Apply bounded-index findings and size handling under [the shared hygiene convention](../conventions/token-budget.md#dev-findings-hygiene-and-integrity); do not treat advisory findings as gate failures.
4. **Independence by input rule, with named degradations.** Sequence 1 runs in an independent executor and records `Review Independence: full` when it is routed. Fresh context claims neither a different model nor filesystem isolation, so independence still comes from never reading a forbidden input (gate 2). The dispatch order is: an invalid AUDITOR route stops. A host-subagent pin that names a host runs the host-subagent review, which records `Review Independence: DEGRADED_HOST_SUBAGENT`, even when a valid AUDITOR route exists. A valid AUDITOR route runs the routed review. Neither holds: `gal pipeline --phase finalize-review` exits non-zero and runs no review. Unreadable or malformed config, a malformed selected route, an unavailable executor, launch failure, timeout, incomplete evidence, or an invalid payload stops finalize with no fallback. The full four-layer table is required for every review, and a dispatched independent reviewer is never claimed when none ran.
5. **Evidence-aligned report.** Every `--- FINALIZE COMPLETE ---` line maps to a proving evidence pointer; no-evidence lines may only read `skipped`/`DEGRADED`/`not-run`, never `done`/`CLEAR`/`LANDED`.
6. **Post-write hygiene-only receipt closes the full time-of-check window.** The Step 1 entry-signal check runs before Sequence 1's review, doc-sync, and merge — drift any of those introduce (including drift from the merge itself) would otherwise reach plan-file deletion unchecked. A second, distinct `gal finalize-check --hygiene-only` receipt runs after the bounded `.dev/state.md` write and before deletion, naming `project-source-doc-existence`, `state-bound`, `durable-layer-commit`, and `finalize-review-shape` as universal rows (plus `contract-roster-parity`/`doc-link-resolution` when applicable, ending with `working-tree-clean`); any applicable row failing it is a STOP that keeps the plan files, never a silent pass-through. A `format` `finalize-review-shape` row is a table delimiter defect on the execution prompt. Repair it with one `table-shape` helper call, then require a fresh hygiene-only receipt bound to the helper commit through `git rev-parse HEAD`. An `owner` `finalize-review-shape` row keeps the plan files. When its summary names the Finalize Review heading, table, cells, or `Review Independence:` line, rerun Sequence 1 with `gal pipeline <prompt> --phase finalize-review`, commit its write-back, and rerun hygiene-only. When it names the `## Requirements` count, correct the requirement bullets in a remediation commit before that rerun.

### Finalize Failure Recovery and Terminal Reverify

A failed full-mode finalize gate is diagnostic. It does not authorize evidence deletion, prompt rewrite, merge, lifecycle close, or relabeling the failure as ordinary unfinished work. Full mode has no format-recovery catalog entry, so no mutation is authorized from that failed gate. Every failed row is `owner`. Read the failing rows, classify the failure class, and take exactly the corresponding recovery route:

| Failure class | Recovery route |
| --- | --- |
| Authoritative command/tool failure | Create or resume a separate remediation plan; remediation owns the mutation and must produce a committed clean state. |
| Results-structure failure or unresolved citation failure | Create or select a bounded evidence-remediation plan and repair only the named evidence contract, then run a fresh gate. |
| Stale goal binding with otherwise clean, passing state | Enter `terminal-reverify`; do not send the plan back through ordinary implementation. |
| Genuinely unchecked work with a non-`DONE` workflow | Resume the ordinary `/gal pipeline` route. |
| `DONE` with unchecked or contradictory state | Treat as terminal corruption; stop and create the required human handback. Never relabel it as ordinary work. |

The canonical recovery state machine is:

```text
failed full gate (every failed row is owner)
      ▼
classified failure class
      │ authoritative/evaluation ────────────────► remediation plan
      │ results structure/citations ─────────────► evidence-remediation plan
      │ stale goal binding, clean passing state ─► terminal-reverify
      │ unchecked non-DONE work ─────────────────► ordinary pipeline
      │ DONE + contradictory state ──────────────► terminal corruption handback
      ▼
committed clean state
      ▼
terminal-reverify (closed, read-only precondition lane)
      ▼
fresh orchestrator goal-backward verification and fresh handback binding
      ▼
rerun full-mode finalize
```

The authority split is binding. **Finalize is diagnostic-only.** **Remediation owns mutation.** **The ORCHESTRATOR owns goal-backward verification** and must write a fresh bound goal record. **pipeline-handback-check owns binding** of prompt bytes, Git HEAD, checked-task projection, cursor state, and goal evidence. No role may substitute narrative status for the receipt owned by the next authority.

`terminal-reverify` is available only for a clean, committed state whose prompt is `DONE`, all tasks are checked, the current-task cursor is cleared, and no retry, interruption, or human handoff remains open. It authorizes only the ORCHESTRATOR's in-process goal-backward verification followed by a fresh handback check, rendering prompt path, prompt SHA-256, `HEAD`, mode, and overall verdict deterministically into a bindable terminal receipt. It must not dispatch implementation, testing, auditing, security work, or remediation; mutate the prompt or plan; create a commit; or perform finalize lifecycle actions. After the fresh handback is authorized, rerun full-mode finalize so its diagnostics observe the repaired and rebound state. Terminal-reverify never chains into finalize, so that rerun is an explicit `/gal finalize` (path A). Never restart the ordinary pipeline on a `DONE` prompt.

### Top-Down Review Stage (cross-task, whole-branch)

Passing task-stage checks do **not** prove the combined branch is coherent. finalize closes that gap with a single top-down, requirement-by-requirement review over the whole branch diff, run once, in an isolated executor dispatched through `gal pipeline <prompt> --phase finalize-review` in this order. An invalid AUDITOR route stops. A host-subagent pin that names a host runs host-subagent, even when a valid AUDITOR route exists. A valid AUDITOR route runs routed. Neither holds: the command exits non-zero and runs no review. **No new agent and no delegation to `golem-architect`**:

- **L1 Truths** — the requirement is an observable behaviour: one diff hunk plus one test name reaching it through its production caller, of the `## Test Plan` row's declared Type or higher; when every covering row is Type `manual`, one diff hunk plus the live output of that manual probe instead.
- **L2 Files** — what must exist for L1 exists and is not a stub: a path plus the non-stub proof.
- **L3 Wiring** — what must be connected is connected and reachable: cross-task seams, the claims rows under the [judgment review protocol](#check-classification-and-judgment-review-protocol), `.dev/project.md` and adapter freshness, and scope drift against `## Requirements`.
- **L4 Trust boundaries** — every new input source, file write, command execution, path derivation and external call the branch introduces, each its own row with one STRIDE judgment. The L4 cell keeps an outer `PASS —`, `FAIL —`, or `N/A —` result, then single-line JSON with exactly `new-trust-boundaries` and `guard-preservation`. Each object has exactly `result` (`pass` or `not-applicable`), a nonempty `reason`, and a nonempty `evidence` array of unique, existing repository-relative `path:positive-line` locations. Both inner results must be `not-applicable` for outer `N/A`; outer `FAIL` remains a failure.

The hygiene check and dispatch-time candidate validation use the same evaluator. It accepts any allowed `Review Independence` value for hygiene, requires `full` for dispatched reviews, and requires `DEGRADED_HOST_SUBAGENT` for host-subagent reviews.

Top-down review ≠ goal-backward verification: the latter is ORCHESTRATOR-owned and is finalize's **precondition**, not part of its review stage.

### Lifecycle-Delegation Boundary

finalize holds **zero** lifecycle authority — it only sequences existing owners:

- **ORCHESTRATOR** owns the goal-backward verify (precondition), Git operations (commit, merge, teardown, tag), and lifecycle close: ABSORBED marking + plan-file deletion + `.dev/state.md` close-out. The independent reviewer never commits, merges, tags, deletes plans, or edits the prompt.
- **STEWARD** contract owns knowledge extraction → durable layer (`README.md` + `docs/`) and provides the **durable-layer commit hash** that gates plan-file deletion. The orchestrator runs it in-process and registers claims. Finalize review compares them with the code.

finalize itself deletes nothing, extracts nothing, and re-verifies nothing.

### finalize ↔ wrap-up Boundary

- **`/gal wrap-up`** = non-destructive session **pause**, callable anytime; it compresses handoff notes and updates session continuity so any session/machine can resume. It does not land or delete anything.
- **`/gal finalize`** = one-shot, gated, **destructive completion landing** (merge + plan-file deletion) for a plan that is actually done.

They reverse-prompt each other (wrap-up in a completed-plan state offers finalize) but never overlap: pausing is wrap-up, landing is finalize.
