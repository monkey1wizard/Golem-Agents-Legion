---
name: gal-finalize
description: "GAL finalize ($gal-finalize / /gal finalize / finalize / 完成計劃 / 落地). Lands and closes a VERIFIED plan: full-mode gal finalize-check receipt → top-down review → doc-sync → merge/teardown → bounded state write → hygiene-only receipt → lifecycle close → last-good tag. Distinct from $gal-wrap-up (session pause / 暫停). Entry: the owner's own finalize request (path A), or normal /gal pipeline completion in the same invocation (path B), each with a verified handback receipt carrying decision: goal-verified and voluntary_response_authorized: true. Outstanding Owner Acceptance stays a real stop."
---

# /gal finalize

Land a plan that is **actually done** and close out its lifecycle. `finalize` is a thin orchestrator: it checks Owner Acceptance, runs a hard full-mode precondition gate, then sequences one top-down four-layer review, dispatched under the Sequence 1 dispatch order, → doc-sync → (if on a worktree/feature branch) merge-to-main + teardown → bounded `.dev/state.md` write + a distinct post-write hygiene-only receipt → lifecycle close → last-good tag.

This is a follow-procedure skill (like `/gal wrap-up`): follow the procedure below directly, do not run a script. The only dispatched part is the Sequence 1 review, through `gal pipeline <execution-prompt> --phase finalize-review`.

## When to Use

- **Path A, explicit entry.** The owner's own message asks for finalize, and the pipeline handback receipt carries `decision: goal-verified` with `voluntary_response_authorized: true`. Use this path for "finalize this plan", "land it", "close it out", and for every resume after a finalize stop.
- **Path B, normal pipeline completion.** `/gal pipeline` produced a handback receipt in this same invocation, verified it with `doctor --verify-receipt`, and that receipt carries `decision: goal-verified` with `voluntary_response_authorized: true`. The pipeline then enters finalize Step 1 itself. The owner sends no second command and gives no routine confirmation.
- When `/gal wrap-up` reverse-prompts finalize because the active plan is in a completed state, this is a suggestion only. The owner must still ask for finalize, and that request starts path A.
- Never start finalize from a stored receipt, a status line, or a prior pipeline final response alone. A receipt from an earlier invocation is stale start authority.
- `terminal-reverify` never enters finalize. It only refreshes the verification record.
- Never restart the ordinary pipeline on a `DONE` prompt. Recovery from a finalize stop is `/gal finalize`.

## Boundary — What finalize Is NOT

`finalize` has sharp edges against the neighbouring commands. Do not let it absorb their jobs:

- **Not `/gal pipeline`** — finalize does **no** build/implement and does **not** own goal-backward verification. It *consumes* a VERIFIED plan as a precondition; it does not produce one. If tasks remain or verification has not passed, finalize hard-blocks and redirects (see the gate).
- **Not `/gal wrap-up`** — wrap-up is a non-destructive session *pause*, callable anytime. finalize is a gated, **destructive** completion landing (merge + plan-file deletion) that resumes from its own interrupted-phase marker. They reverse-prompt each other but never overlap.
- **Not an acceptance shortcut** — landing authority and human acceptance are separate. Neither a finalize request nor a pipeline start accepts an outstanding Owner Acceptance row.
- **Not `/planning` / `/deep-planning`** — finalize never defines or rescopes work.
- **No delete / extract / verify authority** — lifecycle close (ABSORBED + plan-file deletion) and knowledge extraction are **delegated** to ORCHESTRATOR and STEWARD. finalize itself deletes nothing, extracts nothing, and re-verifies nothing.

## Delegated Authority (checking triangle)

finalize **delegates, never re-creates**. The owners it calls:

- **ORCHESTRATOR** — owns end-of-run goal-backward verification (the finalize *precondition*) and lifecycle close (ABSORBED marking + plan-file deletion + `.dev/state.md` close-out row). ORCHESTRATOR is **not** a top-down review owner.
- **STEWARD** (`golem-steward`) — owns documentation-structure: knowledge extraction → `docs/` + `.dev/project.md`.

Sequence 1 is the only dispatched part. It runs in an independent executor chosen by the dispatch order below, through `gal pipeline <execution-prompt> --phase finalize-review`. It is never dispatched to `golem-architect`, and no new route exists. The reviewer writes its designated receipt only. The reviewer never commits, merges, tags, deletes plans, or edits the prompt.

Sequence 2 stays in-process. The orchestrator runs doc-sync under the STEWARD contract and dispatches no STEWARD executor. The orchestrator owns commit, merge, teardown, state write, plan deletion, and tag.

Goal-backward verification is orchestrator-owned and always runs in-process.

## Step 1 — Precondition Gate (hard-block, no action)

If this is the outer finalize invocation, create one stable `invocation_id` and set the consumed format-repair round count to `0`. Otherwise carry both forward without reset. Preserve both across entries and reruns. For any eligible phase-payload write-back in this invocation, pass `--format-repair-context '{"invocation_id":"<invocation_id>","round":<next_round>}'` only to `gal pipeline <prompt>`, where `<next_round>` is the consumed count plus one. When both rounds are consumed, omit the option. Never pass it to executor raw arguments or `gal format-repair`. A payload round consumes a count only when the runtime prints `FORMAT_REPAIR`. Ambiguity refusal prints no such line and consumes no round. Document recovery rounds share the same maximum of two total rounds.

Resolve the active plan the same way `/gal pipeline` does: explicit `@<plan>` / `#file:<plan>` argument first, else the active plan from `.dev/state.md`; if an argument points at a source plan and the paired `.dev/plans/<slug>.prompt.md` exists, use the execution prompt.

**Entry signal, not a pass basis.** finalize starts by one of two paths. Both paths require the pipeline's terminal receipt `.dev/pipeline/<plan-scope-key>/pipeline-handback-check.receipt.md` to carry `decision: goal-verified` with `voluntary_response_authorized: true`, verified with `doctor --verify-receipt` as described below. Step 1 reads those two fields and nothing else from it.

- **Path A** also requires the owner's own message to ask for finalize.
- **Path B** requires that the receipt was produced and verified in the current `/gal pipeline` invocation. The orchestrator checks that origin itself. A stored receipt, a status line, or a prior final response is not path B authority.

The receipt alone is never a pass basis and never a start signal. It does not compare the receipt's `head` to the current HEAD, because Sequence 1 reads the actual branch diff and a docs-only commit landed after handback changes nothing the review would miss. finalize performs no task-level re-derivation: it does not re-run cross-surface checkbox agreement, task-commit existence, cursor state, or executor-log classification for any task.

**Finalize operation.** Before reading `## Owner Acceptance`, resolve `<run-id>`. Read the `run_id:` line of the scope `preflight.receipt.md`. When that file is absent, the pipeline may have archived and removed it: run `gal finalize-check <plan-or-prompt> --retired-run` from the source worktree. It reads the verified success handoff in the Git common directory and writes nothing. Its `run_id:` line is `<run-id>`, and `retired_run: none` means that no run exists. A refusal stops finalize. Never treat a refusal as a missing run. With a `<run-id>`, run `gal usage begin --phase finalize --run <run-id> --worktree <absolute-path> --host <host>`, adding `--host-session <host:id>` when available. Keep the returned `operation_id:`. Without a `<run-id>`, call neither begin nor end and report the finalize operation as `not-run` in Step 4. The operation ends once, before the first archive boundary: Sequence 4 in worktree mode, or Sequence 5 when already on main. An archive attempt can close the run even when it fails afterwards. On a resume after any archive attempt of this run, successful or failed, call neither begin nor end. Report the recorded `terminal_operation_id:`, or `unavailable` when none is recorded.

**Owner Acceptance check (before any substantive Step 1 work).** Read the execution prompt's `## Owner Acceptance` table and its `#### Owner Acceptance Evidence` table under `### Handoff Notes` first. Landing authority and human acceptance are separate. A finalize request or a pipeline start is never acceptance evidence.

1. No `## Owner Acceptance` section, or no rows in it: continue. Ask for no approval.
2. A row is *satisfied* when the evidence table holds a row with the same `OA-NN` ID, an `Outcome` of `accepted` or `waived`, and an `Owner evidence` and `Target binding` that name the owner's actual statement and what the owner evaluated. A row without such evidence is *outstanding*.
3. Every row satisfied: continue to the gate below.
4. Any row outstanding: show the outstanding rows verbatim, write the ACCEPTANCE interruption below, and **stop**. Do the only work this stop allows, which is recording the required handoff and evidence state. Run no gate, review, doc-sync, merge, teardown, or deletion.

The owner's reply decides each outstanding row:

- Explicit confirmation of the displayed rows counts as `accepted`. The orchestrator records the owner's actual statement, the date, and a message reference when one is available. It never invents an identifier.
- Explicit waiver that names the rows counts as `waived`. A waiver is recorded as a waiver and is never reported as a measured PASS.
- A bare "finalize" request, silence, or a resume instruction is neither. It may start path A and cannot invent acceptance.

Record each answer as a row in `#### Owner Acceptance Evidence` with columns `ID | Outcome | Owner evidence | Target binding`. The `Target binding` cell names the criterion and the concrete result or artifact the owner evaluated. Keep the `## Owner Acceptance` columns unchanged.

After the Owner Acceptance check, register each mapped row with `gal usage criterion-result --input <json-path>` and `source_kind: owner-acceptance`. This is evidence recording, including when ACCEPTANCE stops further work. Preserve the owner's actual outcome as `accepted`, `waived`, or `pending`. Supply the frozen `CriterionBinding`, task, TP, gate, source operation, immutable owner evidence references and digest, observed HEAD, and `owner_acceptance_id`. Set `owner_target_sha256` to the digest binding the row's What to check, Expected result, Pass/fail rule, Target binding, and evaluated artifact snapshot. Goal fields are explicit null. If the target is unobservable, use null with `target_reason` and retain status `unknown`. A waiver never becomes a measured pass. Registration changes neither the Owner Acceptance stop rules nor landing authority.

After the owner responds, resolve only the satisfied ACCEPTANCE interruption. The orchestrator then commits only the required handoff and evidence state, before the full-mode cleanliness gate runs. Unrelated dirty output is not the orchestrator's to clean: preserve it, stop for its owner, and never delete or stash it. Refresh every applicable finalize gate on resume, because the earlier receipts predate the owner's answer.

**Recheck accepted targets.** Before merge, check whether review fixes or doc-sync materially changed an accepted criterion or its target. When `finalize-mode` reports `already-on-main`, run the same check before teardown or deletion. A material change requires renewed acceptance of the affected rows, so write the ACCEPTANCE interruption again for those rows and stop. Unrelated metadata or documentation changes do not invalidate acceptance.

- Follow [`conventions/self-bootstrap.md`](../../conventions/self-bootstrap.md) to use the bound executable from an explicit executable root. Shared installation and promotion remain package-manager-owned. Verify each receipt with `doctor --verify-receipt <receipt> --expect-scope <expected-scope>` before trusting it.
- **Before the full-mode gate, normalize `.dev/project.md` and `.dev/state.md`** under [the bounded-index hygiene convention](../../conventions/token-budget.md#dev-findings-hygiene-and-integrity). Report completed repairs/restorations and any `Hygiene debt:` row. Hygiene rows may be `advisory`; a failed gate remains a hard block and cannot be repaired and retried in the same invocation.
- **Run the gate binary in full mode:** `gal finalize-check <plan-or-prompt>` (default receipt: gitignored `.dev/pipeline/<plan-scope-key>/finalize-check.receipt.md`; explicit receipt output and the gitignored whole-suite record are the only permitted writes by the checker command) — **never pass `--hygiene-only` here**; the precondition gate requires the complete check set. The receipt's own `mode: full` line is part of the evidence — a `mode: hygiene-only` receipt cannot satisfy this precondition. Full mode emits these rows in this order: `authoritative-command`, `naming-gate`, `sync-idempotency`, `finalize-mode`, `project-source-doc-existence`, `project-md-bound`, `state-bound`, `contract-roster-parity`, `doc-link-resolution`, `working-tree-clean`. `project-md-bound` and `state-bound` may report `advisory` for repairable bounded-index findings; all other failed or not-run rows remain blocking. No row is per task. `contract-roster-parity` and `doc-link-resolution` appear only when `plugins/gal-core/` exists at the repo root, so a downstream repo sees eight rows.
- **Finalize tests are scoped, run without fail-fast, and bounded by rounds.** Finalize-stage tests run only through `gal finalize-check`. An affected or failures result from a direct `gal test-run` call is not a finalize round and is not finalize test evidence. Full mode never runs a declared whole-suite `cargo test` command. It runs the non-test authoritative commands unchanged. Round 1 selects tests from the branch diff, the workspace consumers of the changed packages, and each task's Acceptance commands, and it reuses a task's TEST results that are bound to the same HEAD. Every test command runs with `--no-fail-fast`, so one failing test binary or package never hides the failures of another. Each test unit is limited to 300 seconds, and a unit over that limit is a `timeout` failure. A failure that is a build failure, has no named case, or has an unavailable selection is a `fail` or `not-run` row whose summary starts with `BLOCKER`. Every failure in a run is reported at once with its unit, its engine issue kind and its output path, followed by the receipt path and the next step. When several scoped test commands fail, one `finalize-failure-list` row repeats all their failures as a single list. Stop on these rows. Hand the fixer the complete list and fix every listed failure in one batch before round 2. Every round is recorded in the round ledger `gal/finalize-rounds/<plan-scope-key>.json` under the git common dir. Scoped mode and whole-suite mode share the ledger, and the tests of the integration merge step join the gate's current round. A restart, `gal pipeline-clean`, deleting `.dev/pipeline/` or removing the worktree does not reset the round count. Plans that one branch carries together are its members. A member is the target plan and every other `.dev/plans/*.prompt.md` in the HEAD tree that the branch changed and that differs from the landing branch tip. With two or more members, they share one ledger `gal/finalize-rounds/shared/<hex>.json` and one three-round limit, and round 1 selects the union of the branch diff and the Acceptance commands of every member. The shared ledger keeps the review of each member apart, and a REVISE from any member opens a new round at the next HEAD. A single-plan ledger that a gal before 0.3.7 wrote makes the new version report `BLOCKER finalize-rounds-ledger-invalid` once the branch has two or more members, and the owner deletes the named ledger. When the ledger cannot be parsed, or the HEAD of its last round is not an ancestor of the current HEAD, the gate reports `BLOCKER finalize-rounds-ledger-invalid`, and finalize stops for human intervention without restarting from round 1. Round 2 reruns the failed cases and the tests the batch fix diff affects. Round 3 repeats that narrowed selection. Every round that ran tests counts toward the three rounds, including a round where everything passed. When the ledger already holds three rounds and a fourth round is needed, the gate reports `BLOCKER finalize-rounds-exhausted` with the remaining failures and the ledger path before any test unit starts, and finalize stops for human intervention. Human intervention means the owner deletes the round ledger named in the message. An agent must not delete the round ledger. The whole suite is never a retry for a failure. Round 1 runs the whole suite when the finalize diff changes `Cargo.lock`, `rust-toolchain`, `rust-toolchain.toml`, the root `Cargo.toml`, `.cargo/config` or `.cargo/config.toml`, or when the owner sets `GAL_FINALIZE_FULL_SUITE=1` for that run. A root `Cargo.lock` that only changes workspace member versions does not trigger it. Other `Cargo.lock` diffs, a nested `Cargo.lock`, a root `Cargo.lock` that exists on only one side, and a `Cargo.lock` that cannot be read or parsed still trigger it. A `Cargo.toml` in a subdirectory does not trigger it. That run builds once in the worktree's stable target without fail-fast, runs each test binary as a parallel unit to completion, runs no doctest, and records a timeout, crash or build failure of one unit without stopping the others. A changed toolchain identity or a whole-suite request reruns round 1 on the same HEAD. Round 2 and round 3 never switch to the whole suite because of a trigger.
- Before trusting any stored receipt pass, run the bound executable with `doctor --verify-receipt <receipt> --expect-scope <expected-scope>` and require exit 0. For manual or legacy-interactive finalize, require `standalone`. For pipeline/coordinator handback and guarded finalize, require `coordinator:<plan-scope-key>` and the matching current coordinator state. Read only the untrusted handback's `binding_scope` to choose the expected scope, verify the handback receipt, then read its decision fields. Coordinator verification failure is a hard stop and never downgrades to standalone. Follow [`conventions/self-bootstrap.md`](../../conventions/self-bootstrap.md) for explicit executable roots and package-manager ownership; shared installation or promotion remains package-manager-only.
- **The receipt is the sole pass-basis.** Use the bound executable from an explicit executable root and verify the receipt with `doctor --verify-receipt <receipt> --expect-scope <expected-scope>` before trusting it. Shared installation and promotion remain package-manager-owned. Proceed only when verification exits zero, every required check passes, and bounded-index hygiene rows are either `pass` or `advisory`. **Any `fail` or `not-run` → HARD-BLOCK** — surface the offending check's **real command output** from the receipt (not a paraphrase). Exit 0 is necessary but the per-check states are authoritative; never wave a check through on a recorded claim.

Two rows need specific reading:

1. **Working tree clean** — `git status --porcelain` is empty.
2. **Mode detected (dual-mode)** — the receipt's `finalize-mode` check (check(f)) decides the mode in this order. Read its `summary` field to determine whether sequence steps 3–4 apply.
   - A non-empty `git branch --show-current` decides alone. `main` or `master` gives `already-on-main`, and any other name gives `worktree`.
   - On a detached HEAD, run `git rev-parse --show-prefix`. A non-empty result means the current directory is not the work tree root, so the check fails.
   - Still on a detached HEAD at the work tree root, run `git rev-parse --path-format=absolute --git-dir --git-common-dir`. When the two paths differ, the work tree is a linked worktree, and the check passes with `worktree (detached HEAD)`.
   - Otherwise the work tree is the main working tree. Compare `git rev-parse HEAD` with the tip of `refs/heads/main` or `refs/heads/master`. A match passes with `already-on-main`. No match fails.
   - The check also fails when neither main nor master exists as a branch, and when any git query fails to run or exits non-zero.

   A `Fail` state stops finalize by the failed-row rule, and its `command` field names the failed git command.

The gate takes no lifecycle action on a failed gate. In full mode, every failed row follows its owner route and stops this invocation. The only formatting recovery applies to an eligible, bound `finalize` receipt in `hygiene-only` mode whose failed or not-run rows are all `format`. This mode is used only for the post-write receipt below. Follow [Bounded Format Recovery](../../conventions/token-budget.md#bounded-format-recovery), carrying this invocation's stable `invocation_id` and consumed-round count. Pass the helper the exact target, receipt, repair, gate, mode, gate attempt, and repair round values, then rerun `gal finalize-check <plan-or-prompt> --hygiene-only --durable-commit <same-hash>` and require a fresh verified pass, the `working-tree-clean` row, and unchanged helper-commit HEAD as specified by the convention. Each helper call consumes one round after exit, whether it succeeds or fails. At most two rounds are shared across this invocation. When both rounds are consumed, follow [Bounded Format Recovery's stop report table](../../conventions/token-budget.md#stop-and-next-action) and do not repair again. Any `owner` row, missing or ambiguous marker/content, stale or unbound evidence, helper refusal/failure, failed rerun, or uncertainty stops finalize. For an `owner` row in hygiene-only mode or helper refusal/failure, follow [Bounded Format Recovery's stop report table](../../conventions/token-budget.md#stop-and-next-action). Recovery repairs supported formatting only. It cannot create review content, human approval, durable-commit authority, or evidence. Full-mode failures, including missing content, remain hard stops. Do not merge, teardown, delete, or tag against a failed receipt.

Finalize proceeds to Step 2 when every row is `pass` or, for bounded-index rows only, `advisory`.

## Step 2 — Completion Sequence (1–5)

Review **must** precede merge: unreviewed work never lands.

After review fixes or doc-sync, rerun full-mode `gal finalize-check` to reselect and execute the current commands. Update independent review when the changed diff affects its conclusions. Immediately before landing, compare the latest selection's integration branch, common base, HEAD, tree, contract digest, and commands with the review binding. A moved integration branch tip is checked at the merge step, not here. Reverify any difference and merge the exact reviewed commit.

Changes to `.dev/project.md` or projection files require full verification unless doc-sync attribution and the exact generator output are proved. The index exception is limited to `## Verified Facts`. External bytes, behavior data, and project configuration must remain identical. Double-render idempotency alone is insufficient proof. Without verifiable attribution, retain full verification.

### Sequence 1 — Top-down zero-trust review (whole branch, once)

Passing task-stage checks do **not** guarantee the combined branch is coherent. finalize runs a single **top-down, requirement-by-requirement** review over the whole branch, once. The owner is chosen by the dispatch order below. A host-subagent pin that names a host takes precedence over a valid AUDITOR route.

**Dispatch (orchestrator).** Run `gal pipeline <execution-prompt> --phase finalize-review`. The executor is chosen by the dispatch order below and starts in a fresh context. Its spec holds only the paired source plan's `## Goal`, `## Requirements`, `## Success Criteria` and `## Test Plan`, the actual branch diff and worktree, the authoritative command, and the bounded reviewer fragment below. It holds no prompt, task audit instructions, prior receipts, status, or verdict history. The dispatch accepts the execution prompt or its paired source plan and takes no `--task`, `--fix`, `--receipt`, or raw spec. Its attempt logs and receipts live under `.dev/pipeline/<plan-slug>/finalize-review/`. Under a host-subagent pin, open the host review with `gal pipeline <execution-prompt> --phase finalize-review --dispatch host-subagent`. Close it with `gal pipeline <execution-prompt> --phase finalize-review --close <attempt-id> --session <session-ref>`. Abandon it with `gal pipeline <execution-prompt> --phase finalize-review --abandon <attempt-id>`.

- **Success needs all of:** a fresh non-empty receipt, an attempt log whose terminal state is `completed`, provider-native session evidence, and the identity and integrity bindings the dispatcher applies. The dispatcher validates the receipt shape and installs it as the one managed `### Finalize Review <date>` block under the prompt's `## Review Results`. A re-review replaces only that block. The source plan, task cursor, coordinator state, and other review blocks stay unchanged.
- **Review Independence.** A dispatched review records `Review Independence: full`. Fresh context claims neither a different model nor filesystem isolation. A host-subagent review records `Review Independence: DEGRADED_HOST_SUBAGENT` and runs only under a preflight pin of `host-subagent` that names a host.
- **Dispatch order.** The first condition that holds decides the result:
  1. An AUDITOR route exists but is invalid: stop with `routing-invalid` and the route detail.
  2. The preflight pin is `host-subagent` and names a host: run host-subagent, whether or not a valid AUDITOR route exists.
  3. A valid AUDITOR route exists: run routed.
  4. Neither holds: `gal pipeline --phase finalize-review` exits non-zero and runs no review. The message names the two fixes: re-run preflight with host-subagent, or configure an AUDITOR route. It prints no `FINALIZE_REVIEW_INPUT` and publishes no text disposition.
- **Every other failure stops finalize with no same-runtime fallback.** That covers unreadable or malformed config, a malformed selected route (`routing-invalid`), an unavailable configured executor, launch failure, timeout, incomplete evidence, and an invalid payload. Write the `Interrupted Phase — finalize / REVIEW` marker, report the recorded stage as observed, and resume with `/gal finalize`.
- **Required evidence.** A routed or host-subagent review publishes required v2 `attempt-expected` and `route-disposition` evidence before the backend call or host OPEN. A publication failure means no launch. Handback requires the latest required `finalize-review` attempt with its unique log, and a missing newest log or a missing `finalize-review` scope fails and never falls back to an older review. A manual finalize without a pin uses the fixed `plan-evidence-` identity of the Git common directory, worktree, and prompt path. It creates no pin, authority, or usage operation. GAL refuses a pin or run switch beside required evidence. This evidence does not replace the version binding of the review selection. See [Required Dispatch Evidence](../../../../docs/workflows.md#required-dispatch-evidence).
- A valid review that contains `FAIL` cells or blocking findings is valid delivery evidence. It is not landing approval, and the REVISE rule below decides what happens next.
- **Test coverage duty.** The review confirms that the tests of each task cover the `pass_condition` of every `test` criterion. Under the `thin` host mode, no TESTER checks this, and the TEST entry proves only that the tests pass, so the review carries the check for tasks without an AUDIT.

**Several members.** When one branch carries two or more members, such as a branch that merged the own branch of each member, finalize every member at the final HEAD. When a fix or a doc-sync changes HEAD, finalize every member again at the new HEAD. Merge every member branch into the integration branch before making any integration fix on it. The dispatcher computes the review spec of each member once and writes the line `Excluded member commits:` into it, which lists the commits that belong only to the other members. A member review excludes only the commits on the Excluded member commits: line of its review spec. Merge commits, integration fixes made after every member branch merged, and shared doc-sync commits stay in the review of every member.

<!-- gal:finalize-review-contract:start -->

**Command selection.** Full-mode `finalize-check` and this review use one selector. Documentation commands require a clean tree, trusted base-revision configuration, the full diff, the feature side of history, and valid bound evidence for every task. Otherwise run the original project commands. The selection binds the declared integration branch, the fixed common base, full HEAD, its tree, plan contract digest, and ordered commands. It does not bind the integration branch tip. The gate runs the current selected commands. This review runs no command and reads the gate's restricted raw evidence view instead. Finalize review no longer prints `FINALIZE_REVIEW_INPUT`.

**Permitted inputs.** The source plan's `## Goal`, `## Requirements`, `## Success Criteria` and `## Test Plan` table (a planning-stage contract declaring each probe's Type, not a recorded result), the branch diff (`git diff main...HEAD`, or `git diff refs/gal/last-good...HEAD` when already on main — Sequence 6 advances `refs/gal/last-good` to the landing commit at every finalize, so that range is everything changed since the previous landing), the working tree, and the gate's restricted raw evidence view for the authoritative command.

**Forbidden inputs.** Every receipt under `.dev/pipeline/<plan-scope-key>/`, including its task folders, every verdict line in `## Test Results` and `## Review Results`, `## Status`, and the verdict lines of `### Handoff Notes`. The Step 1 entry-signal receipt is read before Sequence 1 begins and is not an input to the review. The reviewer derives the must-haves itself from the permitted inputs rather than reusing the goal record's `must_have_1..N`, which is a forbidden input. The one exception is the gate's restricted raw evidence view, which opens only that view's commands, per-case results and output.

**Four layers, per requirement.**

- **L1 Truths** — the requirement is an observable behaviour: one diff hunk plus one test name that reaches the behaviour through its production caller. When the `## Test Plan` row covering the requirement declares Type `integration` or higher, the cited test must be of that Type — a unit test standing in for an integration oracle is a FAIL at L1. When every `## Test Plan` row covering the requirement declares Type `manual`, there is no test name to cite: the L1 evidence is one diff hunk plus the live output of that manual probe, with no backticked test name in the L1 cell.
- **L2 Files** — what must exist for L1 exists and is not a stub: a path plus the non-stub proof.
- **L3 Wiring** — what must be connected is connected and reachable. Cross-task seams, the claims rows that this contract lists for comparison, `.dev/project.md` and adapter freshness, scope drift against `## Requirements`, and the changed-comment check below live here.
- **L4 Trust boundaries** — every new input source, file write, command execution, path derivation and external call the branch introduces, listed as its own row with one STRIDE judgment.

For documentation requirements covered only by `documentation`, `grep`, or `manual` rows, cite in the L1 cell the current diff and the live output of every selected documentation command. Include the command text and the word `output` in the L1 cell.

The L4 cell keeps its outer `PASS —`, `FAIL —`, or `N/A —` result, followed by single-line JSON with exactly `new-trust-boundaries` and `guard-preservation`. Each value is an object with exactly `result`, `reason`, and `evidence`. `result` is `pass` or `not-applicable`; `reason` is a nonempty string; `evidence` is a nonempty array of unique repository-relative `path:positive-line` locations that exist inside the repository. Both inner results must be `not-applicable` for outer `N/A`; use outer `PASS` for other passing cases. An outer `FAIL` remains a failure and cannot be promoted by the inner results. Reject invalid JSON, extra or missing keys, invalid locations, duplicate locations, and fence or comment tokens.

The hygiene check and dispatch-time candidate validation use the same evaluator. It accepts any allowed `Review Independence` value for hygiene, requires `full` for dispatched reviews, and requires `DEGRADED_HOST_SUBAGENT` for host-subagent reviews.

For added or changed comments anywhere in the branch diff, apply the no-comments rule and five exceptions in `conventions/task-quality.md`. Require a reason for each new suppression directive. First express an encodable constraint as a type, an assertion, or a test, then remove only prose made redundant by it. Retain necessary safety knowledge and conditions. Do not expand the review to unchanged legacy comments. This check is part of L3 and does not add a review layer.

The review reads the authoritative command's result and output from the gate's restricted raw evidence view and cites them.

Use the fixed comparison range and verified full Git revision supplied inside this contract. Check HEAD, its tree, and the common base at the start and at the end of the review. A moved HEAD, tree, or common base requires reselection and fresh verification before review can approve landing. The integration branch tip may move during review.

**Review table.** Produce `### Finalize Review <date>` holding a table whose header cells are **exactly** `Requirement | L1 | L2 | L3 | L4` (verbatim column names, checked by exact string match), one data row per `## Requirements` entry, then a findings list where each finding carries a severity and `blocking: yes|no`, then one `Review Independence:` line. Each cell is one of exactly three forms: `PASS — <evidence>`, `FAIL — <evidence>`, or `N/A — <reason>`, with non-empty text after the separator — a bare `PASS`/`FAIL`/`N/A`, or a cell with only whitespace after the separator, is an empty cell. An L1 cell is never `N/A`. A row whose four cells are all `N/A` is invalid. **Every backticked token containing `_` inside an L1 cell must be a real identifier** — a function name, module name, or filename that actually exists under `crates/` — or the row fails citation resolution (skipped when the repo has no `crates/` tree); do not backtick a paraphrase or a made-up name.

**Reviewer boundary.** The only durable file the reviewer writes is the designated receipt. The authoritative command may produce its normal build artifacts. The reviewer never commits, merges, tags, deletes plan files, or edits the execution prompt, the source plan, or any lifecycle or control-plane file.

<!-- gal:finalize-review-contract:end -->

**Write-back (orchestrator).** The review lives in the **execution prompt's** `## Review Results` — never the source plan. `finalize-check`'s `finalize-review-shape` row (hygiene-only mode) resolves whatever path it is given straight to `<slug>.prompt.md` and reads only that file. A Finalize Review written to `.dev/plans/<slug>.md` is invisible to it and the row fails `no ### Finalize Review heading found`, even though the plan-stage reviews (Architecture/Business/Design/Engineering) do live in the source plan — do not follow that precedent here. The dispatcher places a dispatched review there. Any empty cell is a reviewer failure: Sequence 1 is re-run, and no implementer is dispatched. When the `finalize-review` write-back is rejected for format, the ORCHESTRATOR reruns Sequence 1 at most twice inside the same finalize call, dispatched to the same role, then proceeds by the `gal format-repair` budget. When that budget is exhausted, stop and mark `gal-defect` in the stop report. A blocking finding triggers the REVISE stop-line below.

**Claims rows and rounds.** For a plan with a claims table, the L3 comparison, the verdict table, the carried verdicts, and the round limit follow the [judgment review protocol](../../workflows/coding.md#check-classification-and-judgment-review-protocol). The review shares the finalize round ledger with the tests.

On **REVISE**: stop-line (jidoka) — dispatch `golem-implementer` to fix, then re-review to clean, then commit the fix **on the branch**. Do not proceed to merge with an open REVISE. The re-review is a new `--phase finalize-review` dispatch under the same dispatch order.

The `gal-pipeline` custody duty (**Executor output belongs to the task.**) binds this fix dispatch. If the fix dispatch does not end with `completed`, the orchestrator keeps the executor output in place and stops finalize for the owner. The orchestrator never deletes, reverts, or stashes that output to make `working-tree-clean` pass.

### Sequence 2 — doc-sync

- **doc-sync runs in-process, under the STEWARD contract.** The orchestrator does the knowledge extraction, structure-map maintenance, claims registration, reindex, and fresh checks itself. No STEWARD executor is dispatched. It registers each new or changed documentation claim in the [claims table](../../workflows/coding.md#claims-table-and-claims-check) and does not compare claims with code. After the post-reindex full-mode check passes, send the new or changed claims rows through Sequence 1 again under the [judgment review protocol](../../workflows/coding.md#check-classification-and-judgment-review-protocol).
- Before merge, update `.dev/mistake-register.md` from failures established by evidence in the finalized work. If the register is missing, create it from `plugins/gal-core/templates/mistake-register.md`. Include the observed symptom, concrete evidence, correction, and verification indicator. Do not state an unverified cause, add a row without a new supported fact, or duplicate evidence already recorded. This register is a closeout aid, not the durable documentation layer; continue the existing STEWARD extraction and `.dev/project.md` re-sync below in their stated order.
- **doc-sync is MANDATORY, never skipped.** **STEWARD** extracts durable knowledge into the **durable documentation layer** (`README.md` + all of `docs/`, excluding `.dev/plans/` and `.dev/research/`) on **every** finalized plan; `.dev/project.md` is then re-synced as a compressed current-topic index (upsert/replace/prune, never a history append — see `conventions/token-budget.md` § Bounded Current-Topic Index) **after** the durable layer is updated. STEWARD's reindex runs **first, before any adapter-render evidence is collected** — the reindex can change `.dev/project.md`'s content, which flows verbatim into every generated adapter, so evidence collected before the reindex is stale evidence of the wrong content. "doc-sync might cause drift" is **not** a reason to skip — the opposite: skipping it is what leaves the adapters stale. Commit the doc changes on the branch.
- **Provider-memory harvest is pointer-only here.** STEWARD may additionally consider candidates already approved in the plan's `### Handoff Notes` → `#### Approved Memory-Harvest Candidates` (see `conventions/token-budget.md` → Provider-Memory Harvest); finalize performs **no** provider acquisition of its own. Approval is never itself promotion evidence — a candidate is promoted only after STEWARD independently proves the same verified-root-cause-plus-credible-recurrence gate as any other extraction; a gate miss omits the candidate without blocking doc-sync or finalize.
- **Post-reindex double render, canonical-root evidence.** After STEWARD's reindex lands, re-run `gal finalize-check <plan-or-prompt>` in full mode. That command **is** the mechanism — its `sync-idempotency` row runs the in-process repo-adapter render **twice** and confirms the generated adapter (`AGENTS.md`) is byte-identical across the two runs. The render is read-only and writes no adapter file. Do **not** hand-roll a render command for this step. Do **not** cite the precondition-gate's earlier candidate render as this evidence — that render ran before the reindex and reflects the pre-doc-sync `.dev/project.md`, not the reindexed one. Before trusting any gate command's receipt, use the bound executable from an explicit executable root and verify the receipt with `doctor --verify-receipt <receipt> --expect-scope <expected-scope>`. Shared installation and promotion remain package-manager-owned. Cite the fresh post-reindex receipt's `sync-idempotency` row as the proof that doc-sync produced a stable, drift-free adapter set from the **reindexed** content. If that row reports `drifted>0`, the on-disk adapters no longer match the reindexed index: regenerate them with `gal render-adapters`, then run `gal finalize-check` again and cite the new row. A non-idempotent render → STOP (doc-sync is not done until the post-reindex render is stable). Bounded-index advisory findings follow the shared convention.

Doc-sync runs **before** merge so the integration branch receives a complete code+docs unit. Before merge, or before teardown and deletion when merge is skipped, run the accepted-target recheck from Step 1.

### Sequence 3 — Merge into the integration branch (worktree/feature-branch mode only)

The integration branch is the plan's `Integration Branch: <name>` line in `## Status`. A plan without that line uses `main`. Never infer it from a git upstream or from the worktree origin. Skip entirely when already on the integration branch. Finalizing directly on it keeps `refs/gal/last-good` as the fixed base.

1. In the feature worktree, run `git merge <integration-branch>`. Then run `gal finalize-check <prompt> --integration-merge <gate-head>`, where `<gate-head>` is the HEAD at which the full gate passed. When nothing new arrived, the gate results stand. Otherwise only the checks that the merge diff affects run, and the receipt lists every failure at once.
2. Run gal finalize-check with --landing-ready and the same --scope as the merge step. This check is read-only. It writes nothing and runs no test. It passes only when the landing branch tip and the feature branch HEAD are still the ones the merge step recorded as `landing_tip` and `merged_head`. When either moved, it refuses with `BLOCKER finalize-landing-stale`. Do not land. If `git merge-base --is-ancestor <merged_head> HEAD` holds and `git rev-list --no-merges <merged_head>..HEAD --not <integration-branch>` is empty, merge the integration branch into the feature branch again, run the merge step again with the `merged_head` recorded by the refused receipt as `<gate-head>`, then run this check again. Otherwise the feature branch has new work or no longer holds the tested result, so run the full gate again.
3. After that check passes, merge the tested result into the integration branch from its checkout with `git merge <merged_head>`. Do not merge by branch name. After landing, confirm that the merge commit contains merged_head and that its tree equals the tree of merged_head. When git fast-forwards, the new landing branch tip is merged_head itself and counts as the merge commit. When the confirmation fails, stop with Post-land confirmation failed, do not enter Sequence 4, and do not reset the landing branch.

**Detached-HEAD branch (`worktree (detached HEAD)` mode).** Use this branch in place of the `git merge <merged_head>` command of step 3 when `finalize-mode` reports `worktree (detached HEAD)`. First run `git worktree list --porcelain`. If one of its lines is exactly `branch refs/heads/<integration>`, the integration branch is checked out in a worktree. Keep the `git merge <merged_head>` command from that checkout, and skip the rest of this branch. Compare whole lines, not prefixes.

Otherwise the integration branch has no checkout. Run these three preconditions in order from the main working tree root:

1. The main working tree HEAD is detached.
2. `git status --porcelain` in the main working tree prints nothing.
3. `git merge-base --is-ancestor <landing_tip> <merged_head>` succeeds.

When all three hold, land with the following command, and do not run `git merge`:

```bash
git update-ref -m "gal finalize: land <merged_head>" refs/heads/<integration> <merged_head> <landing_tip>
```

The old value `<landing_tip>` makes the update fail when the integration branch has moved since step 2. If a precondition fails or `update-ref` fails, stop before landing. Create no merge commit and do not move the integration branch. After a successful `update-ref`, run the post-land confirmation above unchanged, then run the next step.

**Move the main working tree after an `update-ref` landing.** Before any later Sequence runs, move the main working tree to the new integration tip. If `.jj` exists at the main working tree root, run `jj new <integration>` there. Otherwise run `git switch <integration>`. If that command fails, stop with `Merge state: merged`, and do not enter Sequence 4. On resume with `Merge state: merged` after an `update-ref` landing, before any Sequence 5 commit exists, redo this step before Sequence 4 when the main working tree HEAD is not the integration tip and, with `.jj` at the root, `@-` is not the integration tip either. If an unbookmarked Sequence 5 commit already exists under `.jj`, run `jj bookmark set <integration> -r @-` or stop instead of running `jj new <integration>`. The step is idempotent.

With several members, run the merge step once with the prompt of the first member. Every other member runs the same command at the same gate HEAD, and its run replays the recorded result and starts no unit. Run the landing-ready check once, with the same first prompt that ran the merge step.

Apply the [bounded-index conflict rules](../../conventions/token-budget.md#dev-findings-hygiene-and-integrity) for `.dev/project.md` and `.dev/state.md`; leave unrelated unmerged paths untouched. Other integrity conflicts stop.

- Strategy = **plain `git merge`** — no `--squash`, no `--ff-only`, no rebase. GAL pipelines produce clean atomic per-task commits and isolate concurrent plans by worktree, so each plan is already a clean linear branch: plain merge fast-forwards when linear (clean line) and writes an honest merge commit on real divergence. It never rewrites history and never errors on a clean merge. Every atomic commit is preserved.
- Detached-HEAD exception: the `worktree (detached HEAD)` branch lands by an `update-ref` fast-forward, which is not `--ff-only`. Steps 1 and 2 guarantee that `landing_tip` is an ancestor of `merged_head`, so the update never meets divergence, and the old-value argument blocks a concurrent move. <!-- allow: git-integration -->

### Sequence 4 — Teardown (worktree/feature-branch mode only)

Skip entirely when `finalize-mode` reports `already-on-main`.

If the finalize operation step resolved a `<run-id>`, finish and end the finalize operation, then archive before teardown. Complete every write to the source worktree first, including the finalize receipts and `## Review Results`. Then run `gal usage end --operation <operation-id> --status completed` and retain `terminal_operation_id:` for the report. Archive refuses while that operation is open, also when it names no owner process. Write nothing more to the source worktree, except an interrupted-phase marker when finalize stops here. After the worktree archive, main opens no separate finalize operation or run. A write after the archive, including that marker, makes the proof stale. Before removal, run the archive and verification again. The archived worktree accepts no new operation, so a resume there runs no `gal usage begin`.

1. Run `gal finalize-check <plan-or-prompt> --archive --run <run-id> --source-worktree <absolute-path> --boundary worktree-remove`. Retain `archive_proof_id` and `source_set_id`. The common-dir closeout record also retains these values and the verification arguments. Carry `<run-id>` and this proof ID, `<worktree-proof-id>`, into Sequence 5, because teardown removes the source worktree.
2. Immediately before `git worktree remove`, run `gal finalize-check --verify-archive --archive-proof <archive-proof-id> --run <run-id> --source-worktree <absolute-path> --source-set <source-set-id> --boundary worktree-remove`. Require success and retain `terminal_operation_id`. On refusal, stop removal and keep the worktree.

With several members, Sequence 4 has three steps: every member archives first, each member verifies its archive once before removal, and the worktree is removed only after every verification passes. Write nothing more to the worktree after the first archive. A refused verification of any member stops the removal and keeps the worktree.

The collector derives the complete source set from the run, plan scope, and registered sources. It records the archive set and to-delete set separately, closes publication, checks writers have stopped, and verifies source digests and archive readability. Credentials and authorization headers are redacted before storage, with the redaction rule version and original hashes retained. Source changes or reopening require a new archive. Archive modes produce no full or hygiene-only pass receipt and grant no additional deletion authority. The original orchestrator still executes teardown.

**Retired run: one ZIP at both boundaries.** A run that has a terminal record already has its pipeline ZIP in the primary checkout. Both the `worktree-remove` and the `pipeline-clean` boundary reuse that ZIP and its fixed source set. Neither boundary builds a second full copy. Each one saves in the evidence store the later bodies that removal would lose and that the ZIP does not hold, saves the cleanup operation or its verification there, and then checks the sources, the saved bodies, and stopped writers. These boundaries do not close the evidence or usage records of the run, so later cost records leave the ZIP unchanged. A missing or changed ZIP, a missing success handoff, or an outcome other than `goal-verified` refuses and keeps every source. The commands and their arguments stay the same, and `--prior-proof` must name the worktree proof of the same ZIP. A run without a terminal record keeps the full proofs described here.

Only when neither the preflight receipt nor `--retired-run` gives a `<run-id>`, skip both archive commands. Keep the existing two-argument `gal pipeline-clean <plan-or-prompt>` call. If that call returns `refused`, record the result in the report and leave manual cleanup to the owner.

- Teardown = **cross-runtime plain git**: `git worktree remove <path>` then `git branch -d <branch>`. This is deliberately runtime-agnostic — do **not** depend on harness-only worktree tooling (e.g. `ExitWorktree`).

In `worktree (detached HEAD)` mode, do not run `git branch -d`, because a detached HEAD has no branch to delete. If the worktree root has `.jj`, run `jj workspace list` from the main working tree before step 1 of this Sequence, and record the name of the workspace whose path is the worktree root. After `git worktree remove` succeeds, run `jj workspace forget <name>` from the main working tree. A forget failure does not undo the landing, and you write it to the report. After the archive in step 1, run no jj command inside the source worktree.

### Sequence 5 — Bounded state write, post-write hygiene gate, and lifecycle close (delegated)

With several members, each member closes on its own: every member runs this sequence for its own plan.

**Durable-layer commit is the pre-deletion gate.** The claims table `.dev/plans/<slug>.claims.md` is deleted together with the plan files. ORCHESTRATOR may not delete plan files until STEWARD has provided a concrete durable-layer commit hash confirming the extraction landed. A "STEWARD confirmed verbally" or "doc-sync ran" without a commit hash is insufficient — the hash is the evidence.

The receipt's `durable-layer-commit` check (check(iii)) provides existence evidence for a hash the orchestrator supplies explicitly via `--durable-commit` on the Sequence 5 hygiene-only run (see below): summary `exists: <hash>` = hash is reachable (Pass); `missing: <hash>` = git object absent (Fail); `not supplied` = the flag was omitted (NotRun) — which makes the hygiene-only receipt not-all-pass and fires the STOP below. **The binary only asserts existence — it does NOT authorize deletion.** Deletion stays orchestrator-executed after ORCHESTRATOR reads the receipt and confirms the hash evidence independently. The `Pass` state of check(iii) is necessary but not sufficient for deletion: STEWARD must also have signalled and ORCHESTRATOR must verify the hash matches the Seq 2 durable-layer commit before proceeding.

#### Sequence 5 entry — Bounded `.dev/state.md` close-out write

After doc-sync (Seq 2) and merge/teardown (Seq 3-4, when applicable), ORCHESTRATOR writes the close-out row into `.dev/state.md`. Authority for the shape: `conventions/token-budget.md` § Bounded Session State — this step does not restate that policy, only performs it:

1. **Remove every exact-predicate legacy comment** — any HTML comment opening `<!-- YYYY-MM-DD:` whose body contains both `finalized on main` and `ABSORBED`. A comment merely discussing those words without the date-prefixed opening is untouched.
2. **Upsert one compact row** into `## Recent Close-outs` (`Date | Plan | Landing | Result`), creating the section when absent (an existing repo migrating for the first time). `Landing` = the durable-layer commit hash from Seq 2 (the same hash passed to `--durable-commit` below, whose `exists: <hash>` the hygiene-only receipt's check(iii) confirms).
3. **Trim to the newest two rows** — when a third row would be added, drop the oldest.
4. **Upsert every non-blocking finding into `## Follow-ups`** — for every finding recorded under `### Finalize Review <date>` (Sequence 1) with `blocking: no`, upsert one row into `## Follow-ups`, creating the section when absent, newest first. Each row's `Finding` cell holds the finding as one line with any `|` escaped. When more than 5 rows remain, move the oldest rows verbatim to `.dev/research/follow-up-backlog.md` until 5 remain. Authority for the cap and the move rule: `conventions/token-budget.md`.

#### Post-write hygiene-only receipt (stop-line before deletion)

Run `gal finalize-check <plan-or-prompt> --hygiene-only --durable-commit <hash>` (default: gitignored `.dev/pipeline/<plan-scope-key>/finalize-check.hygiene.receipt.md` — a distinct file from the Step 1 full-mode receipt; both are retained until Sequence 5 close, neither overwrites the other), where `<hash>` is STEWARD's Sequence 2 durable-layer commit. When Sequence 2 produced no separate durable-layer commit (the already-on-main case acknowledged in Sequence 6 below), `<hash>` is `git rev-parse HEAD` instead, still meaning "the last committed change before deletion". This closes the full time-of-check window: repo hygiene drift introduced by the top-down review's fix commits, doc-sync, or the merge itself is caught here, **before** anything is deleted — not just at the Step 1 precondition, which ran before any of those steps. Before trusting any gate command's receipt, use the bound executable from an explicit executable root and verify the receipt with `doctor --verify-receipt <receipt> --expect-scope <expected-scope>`. Shared installation and promotion remain package-manager-owned.

- **Every applicable row is `pass`, or `advisory` for bounded-index rows.** The hygiene-only receipt row inventory maps one-to-one to the binary output rows: universal rows `project-source-doc-existence`, `state-bound`, `durable-layer-commit`, and `finalize-review-shape` plus `contract-roster-parity` and `doc-link-resolution` (which apply only when `plugins/gal-core/` exists at the repo root), ending with the final post-write `working-tree-clean` cleanliness row. Both full-mode and hygiene-only mode run `working-tree-clean` as their terminal evaluator row, verifying that `git status --porcelain` is clean after all in-process renders, state writes, or file operations. `state-bound` in hygiene-only mode requires the `## Recent Close-outs` section to be present (no legacy-shape tolerance) — the Sequence 5 entry step above must have already run. `finalize-review-shape` re-checks the `### Finalize Review <date>` table's mechanical shape (row count, cell grammar, the `Review Independence:` line). A failure on this row means Sequence 1's write-back was malformed and must be re-run under the same limit of two reruns — it is never a signal to change the branch's code.
- **On fail → STOP.** Keep the plan files. Do not proceed to deletion or the last-good tag. Repair the specific failing row under its owner route. Only an eligible `format` disposition may use the bounded recovery route above, followed by a fresh hygiene-only receipt that passes. Never delete plan files against a failing hygiene-only receipt.

#### Main archive before plan deletion

Archive on main when Sequence 4 carried a run, or when `<run-id>` resolves on main by the rule of the finalize operation step. A missing preflight receipt on main never skips the archive after a worktree archive, and a run that the pipeline already archived resolves through `gal finalize-check <main-plan-or-prompt> --retired-run`. In either case, finish main's hygiene-only receipt and closeout data before archiving. When already on main, then run `gal usage end --operation <operation-id> --status completed` and retain `terminal_operation_id:` for the report. After that end, write no more source for this run, except the `ABSORBED` mark, the plan-file deletion, and the state-row commit that the lifecycle close performs after verification, and an interrupted-phase marker, which requires a new archive. A worktree flow ended its operation in Sequence 4 and opens none here, also on a resume after teardown.

1. Run `gal finalize-check <main-plan-or-prompt> --archive --run <run-id> --source-worktree <main-absolute-path> --boundary pipeline-clean`. When Sequence 4 produced a worktree proof, add `--prior-proof <worktree-proof-id>`. Already-on-main flows omit that flag and still build a main proof. Retain `archive_proof_id` as `<main-proof-id>` and `source_set_id`. When main has no run association of its own, archive, verification, and cleanup accept only that worktree proof, verified, unrevoked, unchanged, and for the same run and scope. Otherwise they refuse and keep every source.
2. Before deleting plan files, run `gal finalize-check --verify-archive --archive-proof <main-proof-id> --run <run-id> --source-worktree <main-absolute-path> --source-set <source-set-id> --boundary pipeline-clean`. Require success. On refusal, keep the plan files and runtime sources. Any later source write or reopening requires a new archive and verification.

The main proof preserves the plan, prompt, receipts, and new sources after merge. The common-dir closeout record retains proof identity and verification arguments beyond plan deletion. Archive verification supplements every existing deletion gate below. For a retired run, the main proof refers to the same ZIP, the verified close commit range is recorded as before, and plan deletion, durable documentation checks, and worktree removal keep their original authorization.

If no run was carried, the preflight receipt has no `run_id:` line, and `--retired-run` reports no run, run no archive commands and retain the two-argument `gal pipeline-clean .dev/plans/<slug>.prompt.md` call after plan deletion. That call refuses when the common archive holds a worktree proof or a closure for this scope, or cannot be read. If it returns `refused`, only record the result in the report and leave manual cleanup to the owner.

#### Sequence 5 close — Lifecycle close

On `main`, commit the exact source and prompt deletions and the reconstructible state-row removal before the archive-bound `pipeline-clean` call and before Sequence 6. A successful cleanup records the archive identity, plan scope, and verifiable close commit range in its existing close records. Later task verification and finalize may exclude only the reconstructed range. Other changes, old archives without the binding, and unprovable ranges retain full verification without changing cleanup results.

With `.jj` at the main working tree root, make each Sequence 5 commit with `jj commit`, then run `jj bookmark set <integration> -r @-`. The bookmark move points the integration branch at the new commit. Without `.jj` at that root, this paragraph does not apply.

- **STEWARD** confirms durable knowledge has landed in the durable documentation layer (`README.md` + `docs/`, excl. `.dev/plans/` + `.dev/research/`), **records the durable-layer commit hash** in the report evidence block, and signals ORCHESTRATOR only when the hash is present.
- **ORCHESTRATOR** may delete plan files **only after** (a) receiving the commit hash evidence from STEWARD, passing that hash to `--durable-commit` on the post-write hygiene-only run above, and confirming that receipt's check(iii) reports `exists: <hash>` for that same hash, **and** (b) the post-write hygiene-only receipt above reports `pass` or, for bounded-index rows, `advisory` on every applicable row (including the final post-write `working-tree-clean` row). Then marks the plan `ABSORBED`, deletes `.dev/plans/<slug>.md` + `.dev/plans/<slug>.prompt.md`, and confirms `.dev/state.md` already carries the close-out row written above.
- **ORCHESTRATOR** runs `gal pipeline-clean .dev/plans/<slug>.prompt.md --run <run-id> --archive-proof <main-proof-id>` after the plan-file deletion sentence above when a main proof was built. Without one, use the two-argument call specified above. Copy the cleanup result and any `terminal_operation_id:` into the report. A `refused` result is reported and does not undo the landing. `gal pipeline-clean` checks the current to-delete set, writer state, digests, and archived plan and prompt under the same lock as deletion. Its closeout operation terminates on completion or refusal and stores the actual cleanup result in the common directory. `gal pipeline-clean` removes both finalize-check receipts before Step 4.
- **Plan-file deletion is the last step** so the resume marker survives its needed window. Never delete a plan that has not passed every prior step, including the durable-layer commit gate and the post-write hygiene-only receipt.

Before Sequence 6, confirm that the close commit is on the integration branch. `<close-commit>` is the last Sequence 5 commit. When the main working tree has `.jj`, it is `@-` after the last `jj commit`. Run:

```bash
git merge-base --is-ancestor <close-commit> refs/heads/<integration>
```

If it fails, stop, do not report `LANDED`, and do not write last-good. On a branch checkout, the commit already advances the integration branch, so this check adds no step to that flow. This check applies in every mode.

### Sequence 6 — Write `gal-last-good` marker

After all prior sequences succeed (top-down review CLEAR + doc-sync + lifecycle close), advance the lightweight git tag to the landing commit so `gal restore` has a trustworthy known-good baseline:

```bash
git update-ref refs/gal/last-good <landing-commit>
```

`<landing-commit>` is the durable-layer commit hash provided by STEWARD in Sequence 5 (the last committed change before plan-file deletion). When already-on-main without a separate durable-layer commit, use `git rev-parse HEAD`. `git update-ref` writes the fully qualified canonical ref `refs/gal/last-good`; the legacy `refs/tags/gal-last-good` release-independent marker is not updated.

Record the tag in the Step 4 report (see `gal-last-good marker` line). Failure to write the tag is **non-fatal and non-blocking** — log the error and continue; restore will remain fail-closed until the tag is written on a subsequent finalize.

The finalize operation has already ended at its archive boundary. Run no further `gal usage end` after Sequence 6, and report the retained `terminal_operation_id:`.

## Usage Accounting Preservation

Finalize and pipeline cleanup leave the usage store under `gal/usage/v1/` in the Git common directory unchanged. Finalize never rewrites usage observations, snapshots, assessments, or quota references. Follow [`conventions/usage-accounting.md`](../../conventions/usage-accounting.md) for the cleanup and report rules.

## Step 3 — Idempotent / Resumable (interrupted-phase marker)

finalize is interruptible and resumable without repeating destructive steps. It uses the same interrupted-phase marker shape as `/gal pipeline`, written to the execution prompt `## Status > ### Handoff Notes`:

Use the finalize interrupted-phase format and resume rules in [`conventions/handoff-notes.md`](../../conventions/handoff-notes.md).

At every finalize stop while the operation is still open, run `gal usage end --operation <operation-id> --status stopped --reason <code>`. If that record fails, report the error. The open operation keeps archive refused. A stop after the operation ended records no second end. A resume before the first archive attempt that must write source again begins a new finalize operation for the same run and ends it before that archive. After any archive attempt, run no `gal usage begin` for this run. Set `<code>` to the interrupted phase. The allowed values are defined by `FINALIZE_STOP_REASONS` in `crates/cli/src/commands/usage.rs`. Retain the returned `terminal_operation_id:` for the report.

Every finalize stop leaves a concrete `Interrupted Phase — finalize / <PHASE>` marker with `Status: OPEN`. The phases are `ACCEPTANCE`, `REVIEW`, `RELEASE`, `MERGE`, `TEARDOWN`, and `CLOSE`. The `Resume action` is always `/gal finalize`. Never resume by restarting `/gal pipeline` on a `DONE` prompt.

An `ACCEPTANCE` marker preserves the current `Mode` and `Merge state`, lists the exact outstanding `OA-NN` rows, and carries `What to check`, `Expected result`, `Pass/fail rule`, and the exact `/gal finalize` command to resume with.

Resume rules:

- On resume, run the Owner Acceptance check first, then refresh every applicable finalize gate before continuing.
- After a successful merge, set `Merge state: merged`. On resume with `Merge state: merged`, **never re-merge** — continue only teardown / close. In `worktree-detached` mode with `Merge state: merged` after an `update-ref` landing, before any Sequence 5 commit exists, the resume first redoes the step that moves the main working tree to the integration tip when its HEAD is not the integration tip and, with `.jj`, `@-` is not either. If an unbookmarked Sequence 5 commit already exists under `.jj`, run `jj bookmark set <integration> -r @-` or stop instead of running `jj new <integration>`. That step is idempotent.
- Because plan-file deletion is the final step, the marker lives in the prompt until close completes; a resume always has a marker to read.
- Clear the marker (`Status: RESOLVED`) only when the phase's own completion condition is met.

## Step 4 — Report

The report is **evidence-aligned**: every status line must be backed by a concrete evidence pointer, and a status word may not claim more than its evidence shows.

- **Each `--- FINALIZE COMPLETE ---` line ↔ an Evidence entry.** No status line stands on its own assertion; it must point at the artifact that proves it (receipt path + check state, commit hash, merge commit, deletion confirmation).
- **No-evidence lines may only say `skipped` / `DEGRADED` / `not-run` — never `done` / `CLEAR` / `LANDED`.** A step you did not actually perform, or could not verify, is reported with one of the honest non-completion words. Reserving `done`/`CLEAR` for evidenced steps keeps the report from resting on self-report.

On clean completion:

```text
--- FINALIZE COMPLETE ---

Plan:            <slug>
Finalize operation: <terminal_operation_id | not-run | unavailable> (evidence: usage end output | no run_id line | resume after an archive with no recorded id)
Main closeout:   <terminal_operation_id | not-run> (evidence: `gal pipeline-clean` output | no main proof)
Hygiene debt:    <none | .dev/state.md row> (evidence: completed repair/restoration or outstanding debt)
Mode:            worktree-branch (merged + torn down) | worktree-detached (ref update landed + torn down) | already-on-main (merge/teardown skipped)
Precondition:    finalize-check PASS (mode: full)   (evidence: .dev/pipeline/<plan-scope-key>/finalize-check.receipt.md — all checks pass; read before removal)
Finalize review:  CLEAR                  (evidence: `### Finalize Review <date>` table all-pass; `finalize-review-shape` row pass; Review Independence: <full|DEGRADED_HOST_SUBAGENT>)
Doc-sync:        done                    (evidence: durable-layer commit <hash>; sync idempotency = pass)
Merge:           done | not-applicable   (evidence: merge commit <hash> | ref update <landing_tip>..<merged_head> in worktree-detached mode, plus any jj workspace forget failure | already-on-main)
State write:     done                    (evidence: .dev/state.md ## Recent Close-outs upserted + trimmed to <=2 rows)
Post-write hygiene: PASS (mode: hygiene-only)  (evidence: .dev/pipeline/<plan-scope-key>/finalize-check.hygiene.receipt.md — all applicable rows pass; read before removal)
Runtime dir:      <removed|already-absent|refused> <absolute path> (evidence: single result line from `gal pipeline-clean` that also removes the finalize-check receipts before Step 4)
Lifecycle:       ABSORBED                (evidence: durable-layer commit <hash> [pre-deletion gate]; plan files deleted; state.md closed out)
gal-last-good:   written | skipped       (evidence: `git update-ref refs/gal/last-good <hash>` succeeded | failed non-fatally)

Overall: LANDED

Evidence:
- <one line per status above, naming the receipt / commit / artifact that proves it>
```

Any line whose evidence is missing must be downgraded to `skipped` / `DEGRADED` / `not-run` with the reason — do not print `done`/`CLEAR`/`LANDED` over an unverified step.

On a stop boundary, mirror the active interrupted-phase / handoff marker so the human can answer immediately: what stopped, what was done, and the exact resume step. Print `Overall: LANDED` only with the evidence above. When a plan was accepted by waiver, say `waived`, never `PASS`.

When `/gal pipeline` entered finalize as path B, its final response is this report on landing, or the exact stop with the resume action `/gal finalize`.

## Stop Conditions Reference

| Condition | Action |
| --- | --- |
| Owner Acceptance row outstanding | STOP — show the rows verbatim, write `Interrupted Phase — finalize / ACCEPTANCE`, resume with `/gal finalize` after the owner accepts or waives |
| Accepted target or criterion materially changed before merge or deletion | STOP — renew acceptance for the affected rows only |
| Finalize-review dispatch fails | STOP — no same-runtime fallback, write `Interrupted Phase — finalize / REVIEW` |
| AUDITOR route exists but is invalid | STOP — `finalize-review` stops with `routing-invalid`, even under a host-subagent pin |
| Neither a host-subagent pin that names a host nor a valid AUDITOR route | STOP — `gal pipeline --phase finalize-review` exits non-zero and names the two fixes, and no review runs |
| Full-mode precondition gate miss | HARD-BLOCK — follow the failed row's owner route. Formatting recovery is limited to the hygiene-only route above |
| Top-down review returns REVISE | STOP-line — fix on branch, re-review, then continue; never merge with open REVISE |
| `BLOCKER finalize-multi-plan-invalid` from the gate, such as a member with an unchecked task or a prompt that gives no scope key | STOP — human required. Finish the named plan or remove its changes from the branch, or fix the named prompt or note, then run the gate again |
| Interleaved member history | STOP — human required. The gate reports it as `finalize-multi-plan-invalid` when an open note commit of one member, one that the landing branch tip cannot reach, equals or is an ancestor of a note commit of another member. Land one plan first, then merge the landing branch into the feature branch and run the gate again |
| `BLOCKER finalize-landing-stale` from the landing-ready check | STOP — do not land. The landing branch or the feature branch moved after the merge step. Merge the integration branch into the feature branch again and rerun the merge step with the recorded `merged_head` as the gate HEAD when only landing branch work arrived, otherwise run the full gate again, then run the landing-ready check again |
| Post-land confirmation failed | STOP — human required. The confirmation fails only when the new landing branch tip does not contain `merged_head` or its tree differs from the tree of `merged_head`. After a fast-forward the tip is `merged_head` itself, which passes. Do not enter Sequence 4 and do not reset the landing branch. Report both trees |
| Supported bounded-index conflict | Follow [the bounded-index conflict rules](../../conventions/token-budget.md#dev-findings-hygiene-and-integrity); `.dev/state.md` may coexist with other unmerged paths, which remain untouched |
| Other integrity conflict | Read both stages, leave unmerged paths untouched, then STOP + Interrupted-Phase handoff |
| BLOCKING security / Protected Path finding in the top-down review | STOP immediately — human required |
| Post-write hygiene-only receipt fails any applicable row | STOP — keep plan files, repair the named drift, re-run until pass; never delete against a failing receipt |
| Already on main | Skip merge + teardown — continue to the bounded state write |
| Detached-HEAD precondition fails or `git update-ref` fails | STOP before landing. Create no merge commit and do not move the integration branch. Report the failed precondition or command |
| `jj new <integration>` or `git switch <integration>` fails after an `update-ref` landing | STOP with `Merge state: merged`. Resume with `/gal finalize`, which redoes the step that moves the main working tree before Sequence 4 |
| Close commit is not on the integration branch | STOP. Do not report `LANDED` and do not write last-good |
| Clean completion | Plan LANDED — ABSORBED + files deleted |
