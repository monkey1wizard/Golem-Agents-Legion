---
name: gal-pipeline
description: "GAL pipeline ($gal-pipeline / /gal pipeline / 跑 pipeline / 實作 / implement / run the pipeline). Entry Latch: run gal pipeline-preflight receipt BEFORE any implementation edit. Iterates T-NN tasks: task check -> implement -> commit -> test -> audit when required -> converge."
---

# /gal-pipeline

Run the blocking `T-NN` tasks in order: task check, implementation, commit, test, audit when the [AUDIT decision](../../workflows/coding.md#audit-decision) requires it, and convergence. Judgment checks follow the [judgment review protocol](../../workflows/coding.md#check-classification-and-judgment-review-protocol). After all tasks pass, the ORCHESTRATOR runs the in-process goal-backward verification. A fresh, verified `goal-verified` receipt then enters `/gal finalize` as the last node, after the Owner Acceptance check. Use the active execution prompt, not provider-local memory.

Follow the [bounded acceptance contract](../../workflows/coding.md#bounded-acceptance-contract). Plan TP first, implement first, then verify. Use final-only by default. Reuse valid results and add tests or rerun only for concrete coverage gaps. Differential retains the existing red-proof rules. Unversioned prompts retain their prior semantics until explicit migration.

## Role

Pipeline orchestrator. Advance only on clean task gates and stop only on a checker-authorized terminal decision or an unrecoverable runtime cutoff.

## Entry Latch (binding — no edit before this passes)

Before `gal pipeline-preflight`, run every `Check command` in the execution prompt's `## Preconditions` table, when the section exists. If any result does not match its `Expected result`, stop before task execution, show the unmet rows, and treat the stop the same as a failed preflight. A prompt without `## Preconditions` skips this step.

Before the preflight gate, normalize `.dev/project.md` and `.dev/state.md` under [the bounded-index hygiene convention](../../conventions/token-budget.md#dev-findings-hygiene-and-integrity). Report completed repairs/restorations and any `Hygiene debt:` row. Bounded-index hygiene findings are advisory. Do not run automatic hygiene repair after a gate has failed in the same invocation. Bounded-index hygiene and catalogued format recovery are separate mechanisms. Hygiene repair never edits the execution prompt, and catalogued format recovery never edits `.dev/project.md` or `.dev/state.md`. When `gal state-merge` stops on a same-place conflict, it reports each unresolved place as `<file>:<first>-<last>` with its section, row key, and base, ours, and theirs text, and the stop stands under the same convention. A root adapter that is still over 32,768 B after one repair and re-render is an integrity stop under that convention.

Before any implementation edit, run `gal pipeline-preflight <execution-prompt-path>` and read `.dev/pipeline/<plan-scope-key>/preflight.receipt.md`. Only `overall: pass` permits work. For `fail` or `not-run`, attempt catalogued format recovery under [the bounded format-recovery contract](../../conventions/token-budget.md#bounded-format-recovery) only when every failed row is `format`. Run one `gal format-repair` call for the first `format` row, then rerun `gal pipeline-preflight` and read its fresh receipt. Any `owner` row, helper refusal, or spent budget stops before execution with the contract's exact next action. Resolve an explicit `#file:<prompt>` when more than one plan is active. The receipt is the sole pass-basis. `advisory` is accepted for bounded-index hygiene rows, including `project-md-bound`, and does not convert a failed gate to a pass.

If the plan touches `crates/`, follow `conventions/self-bootstrap.md` before the first gate command. Re-resolve and hash the executable before trusting each gate receipt; a mismatch stops the run.
For every stored pass receipt, invoke that bound executable as `doctor --verify-receipt <receipt> --expect-scope <expected-scope>` and require exit 0 before acting on it. Use `standalone` for legacy-interactive receipts. Use `coordinator:<plan-scope-key>` for receipts produced by a guarded coordinator stage; require the matching current coordinator state. Select scope from the receipt-producing stage's dispatch mode and coordinator binding. A failed, missing, or mismatched verification stops the workflow; never retry with standalone after coordinator verification fails. Keep executable and acceptance roots explicit, and leave shared GAL installation or promotion to the package manager.

## Terminal-Reverify Entry Branch

When finalize routing reports stale goal binding with otherwise clean passing state:

1. Run `gal.exe pipeline-preflight --terminal-reverify <execution-prompt-path>` and require the fresh receipt to pass `Workflow: DONE`, checked tasks, cleared `Current Task`, no open handoff, and a clean worktree.
2. Run only the ORCHESTRATOR-owned in-process goal-backward verification, then a fresh `pipeline-handback-check`.
3. Do not dispatch phases, execute executor work, commit, mutate the prompt, repair evidence, or weaken any gate.
4. Terminal-reverify never chains into finalize and never lands. It ends at the fresh handback receipt. The owner starts `/gal finalize` explicitly (path A).

## Pipeline Handback Authority

`gal.exe pipeline-handback-check <execution-prompt-path> [--stop-at T-NN]` is the sole authority for continuation and voluntary final response. Run it after every convergence gate and before every final response. Read these fields only:

The authoritative tuple is exactly `(decision, reason, voluntary_response_authorized, continue_action)`.
`continue_action` is executable only when `decision: continue`; every terminal decision uses the literal `none` under `legacy_interactive`. Under guarded continuation, the receipt also carries `typed_action`, `coordinator_revision`, and `coordinator_commit`; the checker serializes `typed_action` into `continue_action` for compatibility, and the bound `typed_action` is the authority for the next guarded transition. A guarded terminal decision still has no executable action.

```text
decision: continue | goal-verified | human-required | retry-ceiling | stop-at | design-defect | format-repair | gal-defect
reason: none | security-protected-path | goal-gaps-blocked | head-drift | boundary-scope-decision | convergence-human-repair | prompt-size-exceeded | same-premise-gate-repair | format-repair-exhausted | executor-failure
voluntary_response_authorized: true | false
continue_action: executable only under decision: continue; literal none for terminal decisions
```

| decision | authorized | action |
| --- | --- | --- |
| `continue` | false | Execute the one closed `continue_action`. |
| `goal-verified` | true | Verify the receipt in this invocation, then enter `/gal finalize` Step 1 (path B). Step 1 checks Owner Acceptance first. Return `LANDED` only with finalize evidence, else the exact stop and the `/gal finalize` resume action. |
| `human-required` | true | Stop and return the receipt-backed handback. |
| `retry-ceiling` | true | Stop and return the receipt-backed handback. |
| `stop-at` | true | Stop and return the receipt-backed decision. |
| `design-defect` | true | Stop dispatch and return to source planning with the bound design-defect evidence. Do not enter finalize. |
| `format-repair` | false | Run only `gal format-repair` inside the existing budget, then re-enter the phase. |
| `gal-defect` | true | Stop and report `gal-defect` with the safety state marked unknown. Do not dispatch. |

The closed legacy continue actions are `/gal pipeline <prompt> from <task> [stop-at <target>]`, `run-goal-backward-verification`, `repair-stop-at-target <target>`, and `repair-stop-at-convergence <target>`. A pending valid future `stop-at` is a pipeline action with the target preserved. Repair actions require repairing the named state before rerunning the checker. Guarded `typed_action` values follow the typed coordinator action contract below.

Every `human-required` result requires one valid handback block. Each block carries the three checklist fields `What to check`, `Expected result`, and `Pass/fail rule`, in addition to `Next human step`. Keep the handback procedure in `conventions/handoff-notes.md`. For `goal-gaps-blocked`, write and validate that handback before hashing the prompt or writing the goal-verification record.

The pipeline usage operation that preflight opens ends at most once, and GAL ends it only on a true termination listed here.

- The produced handback decision ends it for legacy and guarded runs. `goal-verified` records `completed`. `human-required` records `stopped` with its verified reason. `retry-ceiling`, `stop-at`, `design-defect`, and `gal-defect` record `stopped` with the decision name. `continue` and `format-repair` keep it open.
- A guarded run also ends it in the driver. `Complete` records `completed`, whatever the result of an invocation that reaches the coordinator. A status read ends nothing. An invocation refused by the argument, recovery contract, or custody checks ends nothing. A `Blocked` reason ends it only when continuing needs a human or orchestrator decision: `retry-limit-exhausted`, `design-defect:`, `security-or-protected-path-finding`, `boundary-violation`, `boundary-widening-recheck-failed`, `format-repair-exhausted:`, and `executor-failure:`. The driver ends it on a `Blocked` reason only when that invocation succeeded or changed the coordinator file.
- Checkpoints keep it open: `AwaitOrchestrator`, `RetryTask`, phase continuation, `entry-latch-pending`, `host-checkpoint-pending`, `attempt-owner-unknown`, `host-close:`, `format-repair:`, an unlisted `Blocked` reason, a `human-required` decision with an unlisted reason, and a refused or failed invocation that left the coordinator file unchanged, unless it shows `Complete`. The driver reports an unlisted reason as a diagnostic when the invocation succeeded or changed the coordinator file.
- A run that continues after a terminal stop uses a new operation, with the gaps listed in the next item. A guarded entry opens it after its entry refusal checks and before it rebuilds the coordinator. A resume, and a legacy run, open it through preflight. An operation recovery opens it after its checks. A checkpoint receipt opens it after the receipt is accepted and before the coordinator write. A host resume opens it before it closes or recovers the host attempt.
- Some writes come before the operation opens, or happen with none. Judging a checkpoint receipt writes evidence. Pending projection journal recovery writes projections. Reconciling a recorded active attempt can write the coordinator. For a live attempt it reports a wait and returns without opening an operation. The handback consumes a pending goal-backward receipt and writes the coordinator without opening an operation, so after an earlier stop a later handback decision records no end until another step opens an operation.
- A refusal before the opening point opens nothing. A refusal after that point keeps the new operation open and keeps archive blocked, unless the driver ends it because the coordinator shows `Complete` or changed to a terminal `Blocked` reason. Examples are a preflight binding refusal during entry, a host resume refused while it closes or attaches the attempt, a failed coordinator write, and a preflight that fails after it opened the operation, including its unresolved host attempt refusal.
- If opening fails at a guarded entry, a checkpoint receipt, an operation recovery, or a host resume, that run refuses. If opening fails inside preflight, preflight reports the failure and continues. A run also continues without a new operation when usage capture is unavailable, when its run association is unknown or absent, or when the run never had a pipeline operation.
- If an end cannot be persisted, GAL reports the error and archive keeps refusing the open writer. A host-mode `gal-defect` stop can leave an open host attempt. Archive waits for it only while `coordinator.json` keeps `active_attempt` or `active_attempt_id`, or while a prompt writer lease for the plan exists. An unterminated implement, test, or audit attempt with neither can be archived when its recorded files are present.

### Pipeline Termination Archive

A run truly ends at `goal-verified`, at `design-defect`, or when the owner abandons a resumable stop. `human-required`, `retry-ceiling`, `stop-at`, `gal-defect`, and `format-repair` are resumable: keep the run records and archive nothing.

- The handback check that produces `goal-verified` or `design-defect` writes its receipt, saves the terminal record, publishes one ZIP in the primary checkout at `.dev/reports/evidences/<UTC end time>__<plan>__<run-or-entry-ID>.zip`, removes this run's records under `.dev/pipeline/`, and prints `evidence_zip`. A guarded driver at either end saves the terminal record only when the handback receipt of the same decision is already written. Otherwise it prints `terminal_record: deferred to pipeline-handback-check` with the run ID, and the handback check saves it. The handback check is still required.
- After that first call, run the same handback check again and read the decision from this second call. For `goal-verified` it writes the archived receipt to the receipt path again, and `doctor --verify-receipt` verifies it against the ZIP. For `design-defect` it only prints the archived receipt, which authorizes nothing: read the fields from that output.
- Cleanup removes only unchanged files that the verified ZIP lists. It keeps plans, prompts, outputs outside `.dev/pipeline/`, lock nodes, and paths that a newer run may have reused, and reports each as `cleanup_incomplete`. Report those lines.
- An archive failure keeps the decision and exit code. It prints the run ID and a retry command. Report both, and run the retry command when its cause is repaired. A retry reuses the ZIP name and end time and never resumes the run.
- Retry after an interruption with `gal finalize-check <prompt> --archive --boundary pipeline-terminal --run <run-id>`. It accepts only a run that has a terminal record.
- Only the owner abandons a resumable stop. After that decision, run `gal finalize-check <prompt> --archive --boundary pipeline-terminal --run <run-id> --abandon`.
- When preflight still refuses after the bounded repair rounds are spent, or a precondition refusal ends the work, archive that chain with `gal finalize-check <prompt> --archive --boundary pipeline-terminal --entry-operation <root-op-id>`. Do not archive while a repair round remains.
- An older `gal` treats the unknown `pipeline-terminal` closure as closing the whole worktree (fail-closed).

Runtime cutoff is recovery-only: write or refresh `Interrupted Phase`, leave a rerunnable resume marker, and never authorize final output or schedule a wake-up. The binary owns dispatch markers, attempt logs, terminal states, and other internals; see `docs/workflows.md` and `docs/architecture.md`.

## Codex / PowerShell Invocation Safety

- Quote `'#file:<execution-prompt-path>'` in PowerShell because bare `#` starts a comment.
- With multiple active plans, require the explicit prompt path; never select the first active-plan row.
- If a receipt or executor-log write under `.dev/pipeline/` is denied by the sandbox, stop and rerun the exact command after approval. Do not role-play the phase.
- Fix mode is `gal.exe pipeline <prompt> --phase implement --task T-NN --fix`. For `TEST` and `AUDIT` origins, unchanged affected files are not a successful retry. An `IMPLEMENT`-origin round normally leaves allowlisted files unchanged. When it changes one, `gal` runs the task boundary check in the same process. A passing check accepts the round, and any other result fails it as `boundary-repair-touched-scope`.
- A Codex functions cell or shell session is a host session, not a dispatch, and follows the host-session rule under `## Headless Executor Dispatch`. The orchestrator never self-elevates or runs an unsandboxed re-check of an executor lookup on its own. A bounded comparison under native approval follows `docs/setup.md` and is granted only by the owner. This bullet does not change the receipt-write rerun bullet above it.

## When to Use

- Use after `## Tasks` and `## Test Plan` exist.
- Use for task-by-task implementation, testing, audit, convergence, and goal verification.

## Syntax

```text
/gal pipeline [#file:<plan.md> | @<plan.md>] [from T-NN] [stop-at T-NN]
```

Resolve an explicit source plan to its paired execution prompt. Without an explicit path, use the active plan in `.dev/state.md`. `from` skips earlier unchecked tasks; `stop-at` stops after the named task.

## Model Assignment

Implement maps to CODER, test to TESTER, and audit to AUDITOR. Verify is ORCHESTRATOR-owned and never dispatched. Supported executors are `claude`, `codex`, `opencode`, `copilot`, and `agy`.

## Continuation Contract

The default `legacy_interactive` profile preserves the v1 invocation and its defaults. The versioned `codex_stop_v1` profile selects guarded continuation; its profile value identifies the contract version and does not select an executor. Do not infer a profile from the executor name.

Dispatch evidence uses `v1` for the existing invocation and marker format. Keep its arguments, defaults, marker grammar, and output order unchanged. `v2` adds bindings for plan scope, prompt digest, task and phase, attempt and session identity, tested commit, working-tree diff, and receipt snapshot. A gate that requires v2 accepts only evidence with the required bindings matching the current task and attempt; legacy v1 evidence remains valid under the legacy profile.

The coordinator's `next_action` is typed by `kind` and `binding`. Actions are `start_task` and `resume_task` with `task_id` and `phase`; `await_orchestrator` with `checkpoint_id`; `recover_attempt` with `attempt_id`; `retry_task` with `task_id`, `phase`, and `attempt`; `complete`; or `blocked` with `reason`. Execute only the single action returned by the current gate. A handback result binds `typed_action` to `coordinator_revision` and `coordinator_commit`; stale or mismatched bindings do not authorize continuation.

The guarded driver stops at the checkpoints that wait for an ORCHESTRATOR decision. A task-quality checkpoint must receive a valid, current receipt before work begins. Boundary and convergence checks must pass before verified progress is projected. After the final task converges, the `goal_backward` checkpoint waits for the ORCHESTRATOR's in-process verification. These gates do not delegate verification or transfer loop ownership: the host remains responsible for each next action and each phase dispatch.

## Runtime Preflight

The preflight route line identifies the resolved executor and model. Keep implement, test, audit, and verify as separate bounded phases. Same-runtime bundling is allowed only when explicitly requested and must record `Verification Independence: DEGRADED_BUNDLED`. Never waive retry ceilings, protected-path escalation, audit stops, interrupted-phase handoff, or final verification.

## Loop-Log

For an in-conversation durable failure or degrade, append one failure-only event with `gal pipeline-log append`; this writes `.dev/pipeline/<yyyymmdd>/loop-log.ndjson` and is forensic convenience, not a workflow gate.

## Headless Executor Dispatch

When routing exists, `gal dispatch-script` emits `OFFLOAD` and `gal pipeline` runs the executor in the binary. Without routing, it emits text dispatch. For a user-requested host-subagent run, the orchestrator follows the host-subagent contract below. OFFLOAD is keyed by `(task, phase, routing)`. Before dispatch, confirm the prompt matches the active plan in `.dev/state.md`.

The binary owns adapter flags, permission bypasses, `effort`, receipt leases, remote fetches, attempt logs, terminal states, contract delivery, and marker grammar. The write root is `.dev/pipeline/`; plan-scoped logs use `.dev/pipeline/<plan-slug>/<task>/`, and raw dispatch uses `.dev/pipeline/<yyyymmdd>/test-direct/`. Read `docs/workflows.md` for the operational contract and `docs/architecture.md` for binary internals.

**Receipt freshness is dispatcher-owned.** Before a local executor starts, the dispatcher acquires a lease under `<workdir>/.dev/pipeline/.locks/` and holds it through receipt verification. Only a `*.receipt.md` file under `.dev/pipeline/` and outside `.dev/pipeline/.locks/` is dispatcher-managed; every other pre-existing path fails closed and is never deleted.

**Executor output belongs to the task.** Changes an executor leaves in the working tree, tracked and untracked alike, belong to the task. The orchestrator never deletes them, never reverts them with `git checkout`, `git restore`, `git reset`, or `git clean`, and never stashes them. Only the owner may authorize discarding them. The only exception is the 2d boundary repair round, in which the executor restores its own out-of-allowlist output under an OPEN `Retry Handoff — T-NN / IMPLEMENT` block that the owner authorized through this contract. When the latest attempt log does not read `completed`, including a `started` marker left when the dispatch process was killed, do not advance the phase, keep the output in place, and re-dispatch the phase once, only after the original dispatch process has exited. If that re-dispatch also ends without `completed`, write a `Human Handback — convergence-human-repair` block per the Human Handback Contract in `plugins/gal-core/conventions/handoff-notes.md` and follow `pipeline-handback-check`. This handback applies when an implement re-dispatch returns `no-writeback` because the kept output already satisfies the task. A re-dispatch can also fail closed because the binary kept a lease under `.dev/pipeline/.locks/`, either the prompt-writer lease or the receipt lease, after a killed or `disconnected-partial` dispatch. A kept prompt-writer lease blocks every dispatch on that prompt. Before `--abandon-routed`, the owner must approve that invocation. When the kept lease belongs to a routed attempt whose dispatcher process has exited and the plan scope has no `coordinator.json`, recover it with `gal pipeline <prompt> --phase <phase> --task <T-NN> --abandon-routed <pid>-<nanos>`. The token is the `attempt_id` of the routed attempt log. That command writes the abandon audit record first. It reclaims a stale custody only when the `owner` record names a process that no longer exists. Then it removes the leases of that token and marks the attempt log `abandoned`. An `abandoned` attempt never passes, so re-dispatch the phase once after the recovery succeeds. If `--abandon-routed` refuses, or the lease belongs to a host-subagent attempt, write the `Human Handback — convergence-human-repair` block instead. Do not delete or edit a file under `.dev/pipeline/.locks/` manually. This duty also holds during Runtime Cutoff Recovery.

**Source-plan comparison before retry.** Before forming any retry instruction for a redispatch, the orchestrator compares the matching `Task` and `Test Plan` in the same source plan. When a reviewer or architect suggestion conflicts with that plan, the source plan wins. Record the conflict and its handling. If the source plan itself is wrong, return to refining or the architect under the planning readiness loop in [coding.md](../../workflows/coding.md). Never rewrite scope in a retry instruction or widen the allowlist at runtime for a retry. Keep the existing retry ceiling, coordinator, host authorization, Protected Paths, and boundary stops.

**No caller-side dispatch time limit.** The executor's configured `timeoutSecs`, enforced by the binary, is the only time limit on a dispatch. The orchestrator never wraps a dispatch in its own time limit, such as a shell timeout or a tool-call timeout shorter than `timeoutSecs`. When a dispatch may outlast the caller's own command timeout, the orchestrator runs it in the background, waits for the process to exit, and only then applies the Three-Condition PASS Threshold. When a host tool yields control before the dispatch exits, the orchestrator waits on the original session handle and never starts a second dispatch for the same phase. A receipt read before the process exits is not evidence.

**A host session is not a dispatch.** A host session is the orchestrator's own tool call or shell. A dispatch is one binary attempt with its own attempt log. When the orchestrator cannot confirm that the dispatch process exited because the host session was lost or its state is unknown, the orchestrator writes `Interrupted Phase` per Runtime Cutoff Recovery, keeps the output in place, and does not re-dispatch because a second writer could collide with a dispatch that is still running. When a later invocation resumes that phase, the kept-lease rule in the custody paragraph above applies.

**Report the recorded stage, not a cause.** When a dispatch ends before `completed`, report the stage the binary recorded, as observed: availability (`Missing`, `Denied`, `Unknown`), launch, provider response, terminal result, receipt, or gate evidence. These are the stages defined by the binary's availability probe and `docs/workflows.md`. A `Denied` or `Unknown` lookup is not evidence that an executor is missing. The orchestrator never infers a cause or an install state from one, and never elevates permissions on its own to re-check one.
Phase-to-role map: implement -> CODER, test -> TESTER, audit -> AUDITOR. Verify is ORCHESTRATOR-owned. Record the `Dispatch:` line before moving to the next phase or task.

### REPORT_LINE Announcement (exact-once, verbatim)

Announce the rendered `REPORT_LINE` exactly once at every implement, fix, test, and audit dispatch. Do not paraphrase or add dispatch narration.

### Three-Condition PASS Threshold (Honest Test Gate)

A dispatch is PASS only when the current-run receipt is a non-empty regular file, the plan-scoped attempt log under `.dev/pipeline/<plan-slug>/<task>/` (or the raw-dispatch log under `.dev/pipeline/<yyyymmdd>/test-direct/`) records terminal state `completed`, and the provider-native session record is present. For v2 evidence, require all applicable bindings to match the current task and attempt. Anything less is not PASS.

### Commit Boundary

The secondary CLI must not run `git commit` or `git push`. The orchestrator owns the task commit after the boundary gate and convergence requirements pass.

### Security Warning

Headless permission-bypass flags grant the secondary CLI full filesystem and terminal access. Enable executor routing only in a trusted environment and surface this warning before first use.

### Runtime Cutoff Recovery

`RECOVER —` Write or refresh `Interrupted Phase`, leave a recovery-only rerun marker, and resume the interrupted phase on the next invocation. Provider turn limits and OpenCode `steps` limits are possible runtime cutoffs, not workflow decisions. Do not self-wake or authorize final output.

### Interrupted implementation adoption

Use [Interrupted Implementation Adoption](../../workflows/coding.md#interrupted-implementation-adoption) when the current standalone routed IMPLEMENT has an adjacent timeout and no-writeback retry. Record the owner's authorization for the retained content and exact committed task delta before preparing a candidate. Verify the candidate receipt, then run normal routed TEST, and AUDIT when the [AUDIT decision](../../workflows/coding.md#audit-decision) requires it. Seal only after every owed receipt has been placed successfully and, when AUDIT is required, the AUDITOR approves the bound delta.

Continue with the normal convergence and handback checks. Reuse valid TEST and AUDIT evidence. Keep the original attempt logs, receipt, and retry counts. Keep the original branch and worktree through the remaining recovery work.

## Dispatch Mode

Resolve dispatch mode from the preflight pin and route. An invalid route always stops. A current-session conversational request pins `host-subagent`, which overrides a valid configured route. Otherwise a present route selects `routed`; with no route and no pinned host, use `text`. The three modes are `routed` (configured executor routing), `host-subagent` (host-managed subagent), and `text` (dispatch instructions for the orchestrator). For `finalize-review`, a present AUDITOR route remains `routed`. The switch phrases are “用 subagent 跑”, “這次走 subagent”, “用內建的 subagent 加速”, “不要開外部 CLI”, “use subagents for this run”, “run with host subagents”, and “do not launch external CLIs.” Return to configured routing with “回到 route”, “用設定的 executor”, or “back to routed executors”.

Before preflight, print exactly `Dispatch mode: host-subagent (requested in this session, host=<h>)` when the session switch selects host-subagent. Use `--host claude` in Claude Code. Use `--host codex` only in a capable Codex Desktop or Codex CLI host. A host capability check must pass before spawning. If the selected host cannot provide the required capability, stop and report the failure. Never silently substitute another mode.

The scope rule is one host subagent per `HOST_SUBAGENT` block and only the task content and allowed files named by that block. Do not delegate orchestration, preflight, task-quality, boundary, convergence, commit, or goal-backward authority. The subagent may read and edit only its assigned task scope, may not commit or push, and returns evidence and an uncommitted diff for orchestrator reconciliation. The TESTER's only out-of-scope writes are red-proof files and isolated checkouts under `.dev/pipeline/<plan-slug>/<task>/red-proof/`; the TESTER must not change tracked workdir files or create unignored files outside `.dev/pipeline/`. Routed TEST and AUDIT dispatches that end `workdir-changed` are eligible for the routed workdir-change trigger in `### 2d`, subject to its no-existing-OPEN-handoff condition.

For each `HOST_SUBAGENT` block, follow its OPEN instruction to record the attempt, then its SPAWN instruction to launch the specified generic subagent with the task spec and authority limits. Close only after receiving the host tool's final result and checking its scoped write-back. A wait timeout, rejection, or missing final result never authorizes close. PASS requires a fresh non-empty regular receipt, a terminal attempt log with `completed`, verified host evidence, and the profile's custody checks. A host `implement` attempt that ends in `no-writeback` passes convergence only when the committed-task witness holds. The task is checked, its `Task Final Commit` is an ancestor of `HEAD`, the worktree has no change outside `.dev/pipeline/` and the execution prompt, and `HEAD` did not move during the attempt. An anchor must also exist. The anchor is an earlier `completed` implement attempt, or the engine TEST evidence with a CLEAR AUDIT receipt when the task requires an audit. The witness does not hold while an implementation recovery exists for the task. Under `legacy_interactive`, `--close` then exits 0 and prints `gal pipeline: host close passed on the committed-task witness: implement made no change to committed task <task>`. Without the witness, `--close` exits 1. Guarded `codex_stop_v1` close does not apply this witness, so a guarded implement `no-writeback` still fails. `no-writeback` in any other phase and all other non-completed states fail. The orchestrator records `Verification Independence: DEGRADED_HOST_SUBAGENT` in the applicable verification result.

CLOSE is profile-aware. Under `legacy_interactive`, use `--close` with `--session`. Under guarded `codex_stop_v1`, close with the existing guarded JSON-action entry using `kind: resume_host_subagent` and the exact binding emitted by the driver after durable checkpoint publication. See [docs/workflows.md](../../../../docs/workflows.md) for the exact entry. Never substitute a legacy close for coordinator-owned guarded work.

`--abandon` is recovery for an unresolved attempt, not a substitute for close. It may abandon any non-cleanup attempt state, including `started`, `model-tier-mismatch`, and `host-session-invalid`. If the attempt is already `completed` or `abandoned`, `--abandon` performs cleanup only and preserves that terminal state. Cleanup-only recovery never restores or republishes artifacts. It tolerates absent artifacts and validates ownership of artifacts that exist. The command takes a stable OS mutex before inspecting or taking over an existing claim; it never deletes the lock file, and it takes over the claim only while holding that mutex. A crash releases the mutex through the OS, allowing a later recovery invocation to inspect the retained claim. Ownership and artifact checks fail closed. If validation rejects after creating a new claim but before any prompt, log, or artifact write, remove only that new claim. Keep any pre-existing claim. If a write may have partially succeeded, retain the claim for recovery. Legacy `--abandon` always refuses coordinator-owned attempts.

Before `--abandon`, the owner must approve that invocation and confirm from observable evidence that the old subagent has stopped and cannot write to the shared receipt. The same owner message may approve the recovery and continuation through the next `OPEN`; no separate approval is required for `OPEN`. Confirm again from observable evidence before the next `OPEN` that the old subagent has stopped and cannot write to the shared receipt. A PID recorded by `OPEN` does not prove the writer is dead. A receipt write observed before stopped-writer confirmation remains part of the old attempt and cannot satisfy the next attempt.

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

The binary validates claim ownership and coordinator state; it cannot observe or certify the human's approval or stopped-writer evidence.

When an ordinary legacy host attempt lost its leases, recover it only with `gal pipeline <prompt> --abandon <attempt> --recover-missing-leases`. This flag requires `--abandon`, a plan-scoped prompt, a matching worktree, and an existing manifest. It refuses `--close`, `--fix`, `--receipt`, `--phase finalize-review`, raw specs, missing manifests, and coordinator-owned attempts before any mutation. While leases remain held, close or abandon the attempt normally without `--recover-missing-leases` first. Before every `--abandon` or `--recover-missing-leases` call, get owner approval and observable evidence that the original subagent has stopped and cannot write to the receipt. Never auto-retry, steal locks, or forge owner stop confirmation. Follow the recovery order: close or abandon the unresolved attempt first, confirm stopped-writer evidence again, and then run `OPEN` again.

Apply R8 subagent authority rules: send the published manifest `spec_path`, attempt ID, phase, task, allowed files, receipt path, and write-back instructions, not the spec body. The message tells the subagent to read the complete spec file before acting. Spawn a generic host subagent only, never `golem-implementer`, `golem-tester`, or `golem-auditor`. The subagent must not commit, push, or edit the execution prompt. Test and audit results go only through the receipt. The SPAWN instruction also requires a final reply of at most 15 lines: the outcome and receipt path, plus the first error with its file and line range on failure. The reply carries no file contents, diff, or passing-test output. Apply R12 tier rules: implement is `light` for every task. Declared files, crate count, protected paths, and dependency count do not affect the tier. Any prior failed attempt for the same task and phase raises an auto-computed `light` to `standard`. More failures never raise an auto-computed tier above `standard`. A tier already `deep` from accepted prerequisite evidence or a manual override stays `deep`. Test is one tier below the accepted implement tier, with a `light` floor. Audit is the maximum of `standard`, the accepted implement tier, and the accepted test tier. Missing accepted prerequisites block audit. Accepted routed or text evidence with no recorded tier counts as `standard`, with source `prerequisite-tier-unknown`, so a tierless implement prerequisite gives test `light` and audit keeps the `standard` floor. Tierless host-subagent evidence stays invalid. Finalize review without an override bypasses `hostSubagentModels` and resolves model `inherit` with no effort override. The attempt log records tier `standard`, source `finalize-review`, and `model_tier_applied: no`. Routed finalize review keeps the AUDITOR route unchanged. The orchestrator spawns on the `model=` value recorded by the `HOST_SUBAGENT_ATTEMPT:` line. It passes `--tier` with `--tier-reason` only for a reasoned manual override, which is permitted in every host-subagent phase. When an earlier attempt for the same task and phase failed at `standard` and the selected tier is still `standard`, `OPEN` prints one `HOST_SUBAGENT_ADVISORY:` line recommending `--tier deep --tier-reason <reason>`. The advisory never changes the selected tier or the `HOST_SUBAGENT_ATTEMPT:` record. Never lower audit or finalize review tiers.

**Host modes.** `--host-mode thin|strict` selects the host-subagent shape for one run. It is a preflight flag with no config key. Without it, `claude` uses `thin` and every other host uses `strict`. The receipt writes `host_mode: <thin|strict>` after `dispatch_mode: host-subagent`. A receipt without that line reads as `strict`. Preflight exits with a usage error when `--host-mode` is given without `--dispatch host-subagent`, when a resumed run with the same `run_id` asks for a different mode, or when the host does not support the mode. Switching modes requires a new `run_id` and a fresh preflight. Preflight never falls back to `strict` automatically.

`strict` keeps the per-phase dispatch described above unchanged.

In `thin`, each task dispatches exactly one implement attempt. The subagent implements, runs `cargo check -p <crate> --message-format=short` for each changed crate, runs `gal test-run --mode affected --base <Task Base Commit> --head HEAD`, and fixes failures. The SPAWN guidance asks for at most three rounds, and GAL neither counts nor enforces that limit. The subagent does not commit, push, or edit the execution prompt. The implement attempt closes before the orchestrator commits. Before that commit, the affected run reports an expected unplaced `uncommitted` `scope-gap` and exits non-zero. The subagent judges its self-check rounds by the selected unit results and any other issues, not by that exit code.

After the commit, the orchestrator runs `gal pipeline <prompt> --phase test`. This TEST entry is the task's only test verdict. For each task that is not an exception, it writes a receipt under `### [T-NN]` in `## Test Results` with `Producer: gal-test-entry`, and it opens no TESTER attempt. When the task-level evidence query fails, or the TEST entry itself fails, the command writes no receipt and exits non-zero. A `thin` task without that receipt still fails converge.

An exception task has a criterion with `source_kind` `test` whose Test Plan row Type is neither `unit` nor `integration`, or whose Criteria cannot be parsed. Only exception tasks open a TESTER attempt at `--phase test`. `thin` writes no criterion results, so `Criterion Evidence` shows the `test` criteria of these tasks as unverified. That line is display-only, and no gate reads it.

The TEST entry proves only that the task's tests pass. It does not prove that each criterion has a matching test or that the tests check each `pass_condition`. Task AUDIT, when required, and finalize review own those checks.

Changing back to routed execution requires no unresolved host-subagent attempt and a new preflight and `run_id`. Never mutate an existing run pin.

## Step 1 — Read Plan and Verify Prerequisites

Resolve the prompt, validate any dispatcher `TASK_REF`, `FROM`, and `STOP_AT`, and require `## Tasks`, `## Test Plan`, no root-level `BLOCKING`, and a workflow that is not `DONE`. Never restart the ordinary pipeline on a `DONE` prompt. When finalize stopped, the recovery is `/gal finalize`. Keep status and mutable write-back in the execution prompt. Do not execute a source plan when its prompt exists.

Read the preflight receipt and follow `conventions/self-bootstrap.md` for the executable recheck. If preflight fails, stop and surface the exact receipt evidence.

---

## Step 2 — Task Loop

Repeat each unchecked blocking `T-NN` in order. At outer workflow entry, create one stable format-recovery `invocation_id` and set a separate workflow-owned consumed-round counter to `0`. Carry both through nested gate reruns, phase loops, and host-close entries. For eligible phase-payload write-back, pass `--format-repair-context '{"invocation_id":"<invocation_id>","round":<next_round>}'` only to `gal pipeline <prompt>`. Do not pass it to executor raw arguments or `gal format-repair`. When both rounds are consumed, omit the option. A payload round advances the counter from its `FORMAT_REPAIR` line. A payload ambiguity refusal prints no such line and consumes no round. A document round is one helper call plus a fresh gate rerun, and it advances the counter once after the helper exits, whatever the outcome. Follow the canonical [bounded format-recovery contract](../../conventions/token-budget.md#bounded-format-recovery). After convergence, run the handback checker and execute its authorized action in the same invocation. Every dispatch spec uses the task and that phase's own agent contract. Follow `conventions/self-bootstrap.md` for the receipt recheck.

### 2a — Working Hours Check

Pipeline execution is **exempt from working-hours by default**; proceed without a working-hours handback.

### 2b — Task Quality Check (ORCHESTRATOR)

Read `conventions/task-quality.md` and require every applicable question to be answered. Missing answers stop the task without write-back or attempt log.

### 2c — Update Cursor

Set `Current Task: T-NN`, commit markers, retry counts, and `Workflow: IMPLEMENT` in the prompt. Resolve stale retry handoff state before starting a new task.

### 2d — Implement, Reconcile, And Commit (CODER / ORCHESTRATOR)

Capture HEAD before dispatch; the executor returns an uncommitted task-scoped diff and must not change HEAD. Require `MODE: bound`, `DISPATCH_KIND: pipeline-phase`, `PIPELINE_PHASE: implement`, and `TASK_SCOPE: T-NN`. The orchestrator runs `gal boundary-check <prompt> --task T-NN`, creates the task commit, records `Task Final Commit`, confirms a clean worktree, and runs the committed-range boundary check. A failed dispatch write-back stops the task. A failed task boundary check runs the boundary repair round below.

**Catalogued format recovery.** The task-loop gates are `boundary` and converge, and their receipts mark every failed row `owner`. The task loop therefore never invokes `gal format-repair`. A failed boundary or converge row follows the phase protocol in this section. Document recovery applies at preflight before the loop and at the finalize hygiene-only gate after it. A fresh preflight issues a new `run_id`, and a resume-pinned preflight keeps its pinned `run_id`. On a resume, a preflight helper commit moves HEAD past the recorded `Task Final Commit`. After the preflight rerun passes, resume at TEST. The TEST entry checks drift and updates `Task Final Commit` when the task files are unaffected, while leaving `Task Base Commit` unchanged. Resuming at AUDIT requires rerunning TEST first, which is slower but safe. Phase-payload write-back in the loop may still use payload repair under [the bounded format-recovery contract](../../conventions/token-budget.md#bounded-format-recovery). Keep the active execution `run_id` stable and use a distinct `gate_attempt_id` for each gate attempt. Semantic task test and review failures continue to follow their normal retry ceilings. A format failure is resent and an executor failure is redispatched to the same role, each at most twice, without a retry attempt. Preserve executor output and never remove a lease manually.

**Boundary Widening Protocol (implement only).** When the sole out-of-allowlist change is a visibility-only edit reusing already-landed prior-task logic (confirmed from the `Task Base Commit..HEAD` diff): widen the task's allowlist in the execution prompt with a one-line justification, commit that allowlist edit alone as a doc-only commit, record a `## Status > ### Deviations` row naming the reused symbol and prior task, then re-run `gal boundary-check` for both the task and committed-range checks before advancing. Any other boundary failure follows the boundary repair round in `### 2d`. When that round does not pass, the task stops and the owner decides through a `boundary-scope-decision` handback. The orchestrator never widens the allowlist to pass a failed check and never reverts, deletes, or stashes output.

**Boundary repair round (implement boundary failure or routed test/audit workdir change).** Under `legacy_interactive` with routed headless execution, run this round once after either (a) the pre-commit task boundary check reads `fail` after an implement dispatch ended `completed`, when Boundary Widening Protocol does not apply, or (b) a routed TEST or AUDIT attempt ends `workdir-changed`. For trigger (a), the round is eligible only when every out-of-allowlist path is absent from the latest implement attempt log's `workdir_dirty_at_dispatch` JSON path array, whose value is neither `truncated` nor `unavailable`; the check is the pre-commit task check, not `not-run`, committed-range, or `state-recording`; and no OPEN `Retry Handoff — T-NN / IMPLEMENT` block exists. Trigger (b) requires only that no OPEN `Retry Handoff — T-NN / IMPLEMENT` block exists, because the workdir was confirmed clean after commit. If either trigger is ineligible, write `Human Handback — boundary-scope-decision` without a repair dispatch.

For trigger (a), write one OPEN `#### Retry Handoff — T-NN / IMPLEMENT` block in `## Status > ### Handoff Notes`. Its `Problem` lists paths from the receipt's `out-of-allowlist:` summary. Its `Evidence` cites the implement attempt log's `workdir_dirty_at_dispatch` line. For trigger (b), its `Problem` lists changed paths from that attempt's stderr and its `Evidence` cites that attempt's `workdir-changed` result. In either case, `Next human step` tells the executor to restore each listed path to its `Task Final Commit` content, delete a listed untracked path, keep a listed path only when the task needs it and say so in its receipt, and change no allowlisted file.

Run `gal pipeline <prompt> --phase implement --task T-NN --fix` once. For trigger (a), re-run `gal boundary-check <prompt> --task T-NN`. For trigger (b), resolve the OPEN block after a successful repair and before redispatching the same TEST or AUDIT phase once. A valid repair and successful redispatch or boundary check completes the round. An invalid repair, failed boundary check, or failed redispatch writes `Human Handback — boundary-scope-decision`. Other non-`completed` results write `Human Handback — convergence-human-repair`. The round changes neither `Test Retry Count` nor `Review Retry Count`.

For a legacy routed TEST ending `timeout-midrun` or `workdir-changed`, the orchestrator may dispatch one host TEST using the host already pinned by preflight. First confirm the routed writer has stopped, restore its changes through the boundary repair round when needed, and confirm the task and HEAD match the routed attempt. Resolve any OPEN Retry Handoff before host OPEN. Keep the original pin unchanged. Record `Verification Independence: DEGRADED_HOST_SUBAGENT` in the TEST result. If the host TEST fails or its evidence is insufficient, hand back to the owner without another host TEST. A pin with `host: none` cannot use this fallback.

For criteria whose covering TPs are all `grep`, `manual`, or `documentation`, the orchestrator runs the checks in-process. Call `gal usage criterion-result --input <json-path>` with `source_kind: orchestrator-check` and the frozen `CriterionBinding`. Put each row's actual command, output, and result in the `source_output` object. Give `output` as printed. It may be empty. `result` is one of pass, fail, not-run, unverified or unknown and equals `outcome`. The command publishes it as immutable evidence under the source operation and registers the result. Supply the row's task, TP, and gate, the source operation, and the observed HEAD, and leave out `evidence_refs` and `source_evidence_sha256`. Evidence that already exists in the store can still be passed with `evidence_refs` and `source_evidence_sha256` instead of `source_output`. Inapplicable goal and Owner Acceptance fields are explicit null. Missing evidence leaves the criterion unverified. Registration creates no TEST attempt and grants no workflow authority.

### 2e — Test (TESTER model — independent evidence review)

Apply the source-plan comparison before forming any retry instruction for a TEST redispatch or implement fix.

Before regression, dispatch, or retry, the TEST entry selects verification using the immutable preflight Git binding, the task base and final commit, current HEAD, declarations, and trusted documentation config. Ambiguous Git history, changed config, behavior-bearing paths, mixed changes, or unproven workflow write-back return to the small task-diff scope of gal test-run --mode task. Both continuation profiles and direct `--phase test` use this rule.

For an eligible unversioned task, the entry emits `DOCUMENTATION_ACTION` and retains `documentation-action.json` under the plan's pipeline directory. The orchestrator runs every selected command for every covered check at the bound commit. Write `orchestrator-receipt.json` with the emitted checkpoint's `checkpoint_id`, `revision`, `prompt_sha256`, `execution_binding_sha256`, and `commit`, plus a unique `receipt_id` and `accepted: true`. Add a `documentation` object containing the emitted `selection` unchanged and a `checks` array. Each check contains `check_id`, the exact argument array in `command`, integer `exit_code`, captured `output`, and its `output_sha256`. Include every selected command for every check exactly once. Preserve failed results as well as successful results.

In guarded mode, submit the receipt through `--submit-checkpoint-receipt`. In legacy interactive mode, repeat the direct TEST entry to validate it. The checkpoint also runs the [claims check](../../workflows/coding.md#claims-table-and-claims-check). A passed checkpoint advances without suite regression or TESTER dispatch, to AUDIT when the [AUDIT decision](../../workflows/coding.md#audit-decision) requires it and otherwise to `### 2g`. Missing, failed, stale, foreign, or replayed evidence cannot advance. Failed checks retain immutable evidence and remain at documentation verification. Run the checks again and submit a fresh receipt after repairing a failure. Converge, handback, terminal reverify, and goal verification revalidate the consumed evidence and its task commit. Do not create a TESTER receipt for this route. Report capture with `source_kind: orchestrator-check` remains evidence registration and grants no workflow authority.

For versioned tasks, ORCHESTRATOR selects declared bounded acceptance units through the plan-bound `gal pipeline` TEST entry, including trusted non-Cargo commands. All acceptance runs through gal test-run, with one compile per commit per platform, 300 seconds per unit, and one complete problem list. Unversioned tasks retain the legacy regression or documentation route. The entry records or reuses task, commit, command, duration, exit code, and output before TESTER dispatch. Preserve an unfinished record and investigate before continuing. Reconcile regression evidence with the TESTER subsection in `## Test Results`.

An unversioned task authorizes Cargo commands only through its own `Acceptance` field. The entry validates the whole group against the finite `cargo test` grammar before it starts any command, then runs each complete argv in source order, and dispatches TESTER only after every required regression succeeds. A complete nonzero exit stays a failure and blocks TEST. Only a selector-confirmed documentation task skips these regressions and TESTER, and a Markdown extension alone grants no exemption. A versioned task runs bounded units of at most 300 seconds each. See [Task Grounding, Parsing, And Recovery](../../../../docs/workflows.md#task-grounding-parsing-and-recovery).

A guarded `codex_stop_v1` run recovers an interrupted regression or an unlaunched IMPLEMENT `--fix` round only through the paired options `--recover-attempt <attempt-id>` and `--recovery-evidence <path>`. Use `--phase test` for a regression or `--phase implement --fix` for a fix. A missing option fails with `--recover-attempt and --recovery-evidence must be paired`. The pair refuses other phases, `--close`, `--abandon`, route overrides, and any mix with another action. The evidence file is a request, and GAL accepts the recovery only when the runtime records prove non-launch or a controlled termination with full cleanup. The orchestrator never deletes evidence, replays an argv by hand, or retries on the strength of investigation text. Ordinary resubmission still stops. One original lineage gets at most one successor. A versioned acceptance refuses regression recovery with `scope-gap: versioned recovery requires bounded successor binding`. A started fix, a live owner, a complete nonzero exit, a manual stop, and a missing record stay stopped. The example and refusal text are in [Controlled Recovery of Interrupted Operations](../../../../docs/workflows.md#controlled-recovery-of-interrupted-operations).

Pipeline dispatch publishes required v2 `attempt-expected` and `route-disposition` evidence before any backend call or host OPEN. A publication failure means no launch. Handback judges declared task scopes and the `finalize-review` scope, selects the latest required attempt, and treats an auxiliary directory as no task. See [Required Dispatch Evidence](../../../../docs/workflows.md#required-dispatch-evidence).

Before dispatch, the TEST entry accepts `Task Final Commit` drift only when the recorded commit is an ancestor of HEAD, the task Files list is nonempty, and neither side of any changed or renamed path matches the task Files. It records HEAD as `Task Final Commit` and adds one Deviation. Git failures, a missing plan record, non-ancestor commits, empty Files, or matching paths reject drift. Skip TESTER only through the verified documentation checkpoint described above. For `legacy_interactive`, read the TESTER receipt's `Verdict` field. When a `legacy_interactive` routed TEST attempt ends `workdir-changed`, apply the routed workdir-change trigger of the boundary repair round in `### 2d`. For other modes, write `Human Handback — boundary-scope-decision`. A TEST dispatch that ends in an executor failure follows the same-role redispatch rule, not the ordinary `implement` rule. For a declared differential TP or an unversioned legacy prompt, require an independent behavior probe only when existing evidence leaves that obligation uncovered, then run the unchanged test and command in isolated checkouts at `Task Base Commit` and `Task Final Commit`. Accept `red-proof: assertion` when base reaches and fails the intended assertion and final passes. Accept `red-proof: missing-symbol` only under the full declaration, diagnostic matching, base-cleanliness, and final-pass conditions in the [authoritative red-proof definition](../../workflows/coding.md). The receipt records exactly one kind and includes both commit hashes, command, test path and content hash, intended assertion, outcomes, and, for `missing-symbol`, every base diagnostic's code or class, named symbol, and matched declared symbol. Any base diagnostic outside the `missing-symbol` rule makes the run not red-proof. Setup failures, zero selected tests, and environment failures do not count. For document-only tasks, record why red-proof does not apply. Document inspection is not evidence of new red/green execution. The pipeline-bound tester receipt must begin on its first line with `### [T-NN] YYYY-MM-DD`, contain the complete task-scoped test subsection, and contain no metadata or preamble before that heading. The control node validates it and writes it under `## Test Results`. Generated test and audit dispatch instructions name the receipt path and require this same heading-first form. Reconcile every covering `TP-NN` outcome under `## Test Results`. A semantic failure increments the retry count and dispatches implement fix mode below the ceiling.

### 2f — Audit (AUDITOR model — independent audit)

Run this phase only when the [AUDIT decision](../../workflows/coding.md#audit-decision) requires it for the task. Otherwise go to `### 2g`. The convergence and handback receipts record the decision and its reason. The AUDITOR follows the [judgment review protocol](../../workflows/coding.md#check-classification-and-judgment-review-protocol).

Apply the source-plan comparison before forming any retry instruction for an AUDIT redispatch or implement fix.

Apply the evidence identity rule to `Task Final Commit`. If input coverage of every unit in the range is established and evidence identity is unchanged, AUDIT accepts the original result, updates `Task Final Commit`, and records one Deviation. Otherwise, AUDIT fails and lists each unit and its reason. Require unchanged HEAD around dispatch, and a task-scoped receipt subsection placed under `## Review Results`. For `legacy_interactive`, read the AUDITOR receipt's `Verdict` field and `AUDIT_REVIEW` marker. When a `legacy_interactive` routed AUDIT attempt ends `workdir-changed`, apply the routed workdir-change trigger of the boundary repair round in `### 2d`. For other modes, write `Human Handback — boundary-scope-decision`. An AUDIT dispatch that ends in an executor failure follows the same-role redispatch rule, not the ordinary `implement` rule. Reconcile the verdict and evidence. APPROVE with no BLOCKING advances. A blocking result retries implement fix mode below the ceiling. Security or Protected Path findings, high or critical findings, and retry ceiling stop immediately.

### 2g — Mark Task Complete And Converge State

Update the source plan, execution prompt, and `.dev/state.md` only after implement and test pass, and after audit passes when the task requires it. Mark `T-NN` checked, record the final commit, clear the cursor, re-read all three surfaces, and require `gal boundary-check <prompt> --task T-NN --boundary-kind state-recording` followed by `gal pipeline-converge-check <prompt> --task T-NN`. Both binary gates must pass. Then run `pipeline-handback-check` and execute its one literal action.

### Usage Capture

The pipeline captures usage automatically after each attempt terminal path, including retries and resumes. Capture never changes the execution outcome, the retry policy, or any receipt. A capture failure leaves the report partial or unavailable, with its reason. Follow [`conventions/usage-accounting.md`](../../conventions/usage-accounting.md). Usage capture never dispatches goal verification, and Step 3 stays in the orchestrator process.

## Step 3 — Orchestrator Goal-Backward Verification

After all tasks converge, consume `run-goal-backward-verification` in-process. Run terminal reverify, hash its receipt into the goal record, verify Truths, Files/Components, and Wiring. Goal verification reuses the TESTER evidence for the same HEAD, runs no tests or builds, and reports a gap when that evidence is missing. Stay inside the [ORCHESTRATOR scope](../../workflows/coding.md#orchestrator-scope). Write a bound `VERIFIED` goal record. The record requires continuous non-empty `must_have_1` through `must_have_N` fields. `Workflow` is advisory prompt metadata. The checker validates freshness and state consistency only. It never performs semantic verification.

For `GAPS_FOUND`, write exactly one `Human Handback — goal-gaps-blocked` block before hashing the prompt or writing the goal record. For `BLOCKED`, write the typed handback. Fill `What to check`, `Expected result`, and `Pass/fail rule` in every handback block. Run the checker and follow its receipt.

After goal-backward verification, retain the original receipt as immutable evidence and call `gal usage criterion-result --input <json-path>` for each goal criterion with `source_kind: goal-verification`. Bind the frozen criterion, source operation, source evidence digest, observed HEAD, and evidence references. Set `goal_spec_sha256` to the digest of the source Goal, Success Criteria, and goal criterion set. If that target cannot be observed, use null with `target_reason` and retain status `unknown`. Owner Acceptance fields are explicit null. This registration records only criterion evidence. Run the existing handback and goal authorization checks independently.

## Step 4 — Final Gate

On `goal-verified`, enter finalize as the last node. Enter only when the receipt was produced in this invocation and verified with `doctor --verify-receipt <receipt> --expect-scope <expected-scope>`, and it carries `decision: goal-verified` with `voluntary_response_authorized: true`. A stored receipt, a status line, or a prior final response cannot start this path. Add no routine confirmation before merge or deletion.

1. Follow `plugins/gal-core/commands/gal-finalize/SKILL.template.md` Step 1, beginning with its Owner Acceptance check. Pipeline startup is never acceptance evidence.
2. When Owner Acceptance rows are outstanding, show them verbatim, write `Interrupted Phase — finalize / ACCEPTANCE`, and stop. Return the exact rows, what to check, the expected result, the pass/fail rule, and the `/gal finalize` resume command.
3. When no row is outstanding, run the finalize procedure, whose review covers the whole branch also for tasks without AUDIT, through Sequence 6 under the finalize skill's gates, review stops, conflict rules, custody rules, hygiene gates, and no-push rule. Only Sequence 1 runs in an independent executor, through `gal pipeline <execution-prompt> --phase finalize-review`. The orchestrator keeps doc-sync, Git operations, and lifecycle authority.
4. Report `LANDED` only with the finalize report's evidence. Otherwise report the exact stop and the `/gal finalize` resume action.

Other terminal decisions are unchanged: `human-required`, `retry-ceiling`, and `stop-at` return their handback without entering finalize. `design-defect`, `format-repair`, and `gal-defect` complete the eight handback decisions. On `format-repair:<phase>`, the orchestrator may use only the existing `gal format-repair` budget. On `format-repair-exhausted:<phase>` or `executor-failure:<phase>`, stop and report `gal-defect`. When the guarded coordinator carries a persisted design stop, preserve its bound `typed_action`, revision, and commit. The legacy receipt uses `reason: same-premise-gate-repair`. Both profiles stop dispatch and return to source planning. The design stop never authorizes finalize. Existing security, Protected Path, boundary-scope, high or critical audit, retry-ceiling, stop-at, and goal-verified precedence remains in force. Goal-backward verification remains an ORCHESTRATOR-owned in-process action.

## Non-Script Fallback

If the script cannot run, use the equivalent `gal dispatch-script` phase invocation with the explicit `#file:` prompt path. With routing, follow the emitted `OFFLOAD`; without routing, role-play the named phase. Verify remains in-process.

## Stop Conditions Reference

Autonomy waives no human-required stop. Runtime cutoff and ordinary progress are recovery/continuation states, not handback authority.

| Condition | Action |
| --- | --- |
| BLOCKING security vuln or Protected Path | STOP immediately — human required |
| Conditional security audit leaves high or critical findings open | STOP immediately — human required |
| `Test Retry Count` reaches 3 | STOP before 4th attempt — human required |
| `Review Retry Count` reaches 3 | STOP before 4th attempt — human required |
| Pipeline preflight remains `fail` or `not-run` after catalogued recovery, or any failed row is `owner` | STOP before execution — retain the receipt and give the contract's exact next action |
| Two bounded format-recovery rounds have been consumed in any success/failure combination and a gate still fails, the helper refuses, or consumption is uncertain | STOP — retain the last failed receipt and give the contract's exact next action. Do not start a third round |
| `## Preconditions` check result differs from `Expected result` | STOP before task execution — show unmet rows, same as failed preflight |
| Goal-backward verify returns GAPS_FOUND or BLOCKED | STOP — surface gaps, human required |
| Three-surface convergence gate fails (2g) | STOP immediately — repair convergence before advancing |
| TEST entry reports `Task Final Commit drift` | STOP. Resolve the reported ancestry, task Files, or changed path issue before retrying. |
| AUDIT entry reports `Task Final Commit drift` | Apply the evidence identity rule. If input coverage is incomplete or evidence identity changed, AUDIT fails, lists each unit and its reason, and does not dispatch. |
| HEAD-drift detected after any dispatch returns | STOP immediately — record Deviation; no automatic revert |
| 2d task boundary check reads `fail` | Run the boundary repair round once — follow its outcomes |
| 2d task boundary check reads `not-run`, or the committed-range or 2g boundary check reads `fail` or `not-run` | STOP immediately — follow the phase protocol |
| An ordinary `implement` dispatch ends without `completed` and leaves working-tree changes | STOP the phase — keep the output in place and re-dispatch once. If it again ends without `completed`, hand back via `Human Handback — convergence-human-repair` |
| `gal pipeline-converge-check` reports `prompt-size-exceeded`: the execution prompt is over the runtime limit of 1048576 bytes | STOP — human required. Hand back via `Human Handback — prompt-size-exceeded` with producer `PIPELINE` and phase `CONVERGE`. The owner shrinks the prompt. A guarded `--resume --phase converge` reaches this stop when `prompt-size` is the only failed preflight row |
| A fix, TEST, or AUDIT dispatch ends in an executor failure | The driver dispatches the same role again at most twice, then stops as `executor-failure:<phase>`. A `workdir-changed` result keeps its current route |
| `stop-at T-NN` reached and re-proven by the checker | STOP — return the receipt-backed decision |
| Runtime step or turn limit interrupts a phase | RECOVER — write/refresh `Interrupted Phase — T-NN / PHASE` |
| Fresh handback receipt returns `goal-verified` | CONTINUE into `/gal finalize` Step 1 (path B). Stop only at an outstanding Owner Acceptance row or a finalize stop, and name the `/gal finalize` resume action |
| Terminal-reverify receipt returns `goal-verified` | STOP — never chain into finalize |
