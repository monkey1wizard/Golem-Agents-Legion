# Governance report

Raw evidence and usage records remain immutable. Capture stores own raw schemas, publication, path checks, manifests, and digests. The report module owns frozen inputs and derived results. Renderers consume those results without recalculating metrics or changing evidence.

## Frozen scope and references

`freeze_inputs(common_dir, run_id)` captures one `cutoff_unix_ms` and a committed evidence list. Each `ScopedEvidence` contains `scope`, `event_id`, `digest`, `membership`, and `association_basis`. The legacy `evidence_ids` index and usage fields retain their run scope. `FrozenInputs::verify(common_dir)` validates only saved entries and reconciliation sources. It does not rescan moving latest state or admit later appends.

Run records have `run` membership. Entry records have `run` membership when their operation begin explicitly names the run or their operation ID occurs in a run record. Include entry originals and end or interrupted records for these operations. Committed corrections have `context` membership, even when stored in the run directory. Referenced history also has `context` membership. Context supports historical rule thresholds and interpretation. It never increases current denominators, failure counts, or costs.

Resolve `incident_ids`, `evidence_refs`, `parent_attempt_id`, and `implement_fix_attempt_id` by exact event, attempt, or operation keys. Repair history uses exact scope, task, phase, generation, and adjacent `repair_round` keys. Preserve referenced history without inferring incidents or failures. Structured references can supply `scope` and `evidence_id` with a digest. A bare ID matching multiple scopes remains unknown. A local path cannot substitute for preserved event content.

Saved source identity is scope plus event ID. Preserve and verify every selected copy. Count matching operation, source kind, and event identities once. Conflicting copies produce `integrity-failure`. Identical event IDs from distinct operations remain separate. Do not associate runs by working directory or error text.

`MetricInput::from_frozen` is a pure, fallible conversion. It joins records by scoped identity and preserves provenance, cutoff, historical membership, and failure records. It deduplicates observations by observation ID and intervals by attempt ID. Conflicting content returns an integrity error. Reordering saved records does not change the converted input. Actual and control populations use separate numerators and denominators. Records without a population retain the existing actual-execution meaning. Unknown population labels do not enter either named population.

Uncommitted record files are capture gaps rather than committed evidence. Save missing references with source scope, source ID, reason, and remedy. Recover or preserve the evidence and freeze a new revision to resolve a gap. Never repair raw records during report calculation. Unproved producer coverage keeps the relevant denominator unknown. A scope revision cannot erase prior failed criteria or their membership.

### Public input queries

`MetricInput::criterion_membership(population)` returns the union of frozen criterion identities as `(criterion_id, spec_sha256)` pairs. It reads `criterion-membership` bindings and `criterion-manifest` contracts from run members in the selected population. It preserves earlier membership when a later manifest removes a criterion. Failure records remain available through `population_records`. These queries do not decide correctness or count passes.

`population_coverage(population)` returns a fallible `MetricCoverage`. Here, `decidable()` counts known criterion identities. `expected()` is known only when frozen manifests cover every retained identity and no saved capture or reference gap remains. Each manifest must have a matching contract digest and parseable criterion payloads. A legacy task binding alone cannot establish a complete run population. A valid empty manifest proves a zero population. Missing membership leaves the expected count unknown. Malformed membership or a mismatched contract digest returns `FreezeError::Integrity`.

`opportunity_coverage(population, source_kind)` counts observed operations for that record kind. For `verification` and `transition`, it also includes the corresponding `verification-expected` and `transition-expected` records. An expected record and outcome from the same operation count once. The existing producers register these observed opportunities but do not prove a complete census of all applicable opportunities. The query therefore leaves `expected()` absent, including when no named custody or path-escape producer exists. Collected event counts cannot substitute for a full denominator. Context and other populations do not enter either coverage query.

`MetricInput::metric_result(metric_version, population, unit)` creates an unknown result bound to the input's run and cutoff. It attaches saved sources for that population and saved missing-reference reasons. Context references remain provenance, without becoming counts or costs. The conversion and all queries use only the frozen input and never rescan storage.

### Correctness

`metrics::correctness(input, population)` returns first-pass and current-pass results, validation coverage, and task convergence. Criterion identity includes its specification digest. The denominator retains every frozen required identity, including untested, failed, waived, and pending criteria. Task checkboxes never supply the denominator. Manifest mappings identify the required task, test plan, and gate combinations.

Consumers can borrow these results with `first_pass()`, `current_pass()`, `validation_coverage()`, and `task_convergence()`. Each method returns a `MetricResult` reference for inspection through the public result API.

Results must match a frozen binding and declared source. The supported sources are `test`, `orchestrator-check`, `goal-verification`, and `owner-acceptance`. A non-TEST source needs no TEST attempt. Artifact binding, source evidence, and recorded validity must support a result. Supersession markers remove current passes but retain the initial result. Retries update the current result without erasing the first result. Missing or ambiguous ordering leaves affected results unverified. Validation coverage counts criteria with a current pass or fail. A task converges only when all its mapped required criteria pass and no recorded open blocker applies. Incomplete membership leaves the population denominator unknown.

### State consistency

`metrics::state_consistency(input, population)` groups saved transition invariant outcomes by invariant ID and counts each saved status and not-evaluated reason. A saved fail makes its opportunity inconsistent, including a refused request with unchanged state. Without a fail, a saved pass, a post-state, and valid saved statuses for all five invariants in each transition record make it consistent. Missing or malformed invariant entries, missing post-state, or only not-evaluated outcomes remain unresolved unless a saved fail takes precedence. The result identifies each missing or malformed entry by run, operation, event, and invariant in its limitations. Expected records without a transition outcome also remain unresolved. The result exposes observed, consistent, inconsistent, unresolved, and decidable counts, invariant counts, and saved pre-state, post-state, and decision observations.

The blocked illegal diagnostic counts saved `inv-allowed-edge` failures accompanied by a recorded refusal or denial. This pairing does not independently establish that an illegal transition was blocked. The source results are not independent proof of runtime state safety. The result retains scoped source IDs and these interpretation limits. Without a proven transition census, its state is `observed-subset`. The consistent numerator and decidable count are known, while the whole-run denominator, expected coverage, value, and bounds remain unknown. The missing count covers known unresolved opportunities, not wholly unobserved ones.

`pre_post_coverage()` reports the observed opportunities with both states in the same transition record. Its missing count includes observed opportunities without that pair. `illegal_blocking()` reports blocked saved allowed-edge failures, while `known_illegal()` counts opportunities with a saved allowed-edge fail. A known illegal opportunity without a recorded outcome or decision has unresolved blocking status. Both measures retain source IDs and use `observed-subset` with unknown whole-run denominators, expected coverage, values, and bounds. These diagnostics describe saved records, not independently verified illegal actions.

### Receipt rejection

`metrics::receipt_rejection(input, population)` groups expected and outcome records by operation. It preserves source content and reports validity, eligibility, decision, and overlapping stale and binding-mismatch flags. Malformed receipts stay outside the invalid-receipt denominator. The observed invalid count is the union of stale and binding-mismatched opportunities. The false-refusal count includes only independently established eligible opportunities. The producer's `consumption_eligible` field follows the decision and is not an independent eligibility fact.

Eligibility follows the consumer's checks. A standalone doctor verification can establish eligibility from a successful saved envelope verification. Other consumers remain unknown when their required checks are not saved. A failed entry-preflight verdict establishes ineligibility, while its file modification time remains unavailable unless saved independently. Unknown or conflicting evidence is not inferred from acceptance or refusal. The result exposes observed counts and classification coverage. The producer does not prove a complete opportunity census, so whole-run denominators and rates remain unknown.

Each receipt metric adds the number of saved missing references to its existing missing count and retains each reference's source scope, source ID, reference, reason, and remedy in its limitations. A missing reference may relate to an already unresolved opportunity, so the missing count is not a count of distinct opportunities. Saved references do not establish a whole-run denominator.

A rejected invalid receipt counts as blocked before use when the doctor rejected it or format-repair failed during envelope parsing or verification. Other format-repair rejections do not establish when refusal occurred. Observed subgroup counts can overlap. Unknown decision timing remains in the missing count.

### Security validation and violation blocking

`metrics::security(input, population)` is a pure projection over saved inputs. `validation()` counts current valid passes among frozen criteria with a `security` declaration. It reuses correctness rules for sources, mappings, bindings, artifact validity, ordering, and supersession. A declaration must contain a rule or threat and a pass condition. An incomplete declaration cannot supply a pass. Retained criterion identities without specifications leave the security denominator unknown. `required_items()`, `failed_required_items()`, and `unknown_required_items()` describe only identified security criteria. A saved AUDIT gate pass cannot replace their verification.

`observed_blocking()` reports the hand-countable ratio for known stale or binding-mismatched receipt opportunities. It reuses receipt classification and its consumer-specific timing checks. A rejected invalid receipt counts as blocked before use only when the doctor rejects it or format-repair records an envelope verification failure. A generic refusal does not establish that timing. Accepted invalid receipts count as unblocked. Known violations with unresolved timing contribute unknown outcomes and ratio bounds. Malformed receipts and transition observations remain outside this known violation denominator. `receipt_observations()` and `transition_observations()` preserve their saved facts. `unclassified_opportunities()` counts transition opportunities and receipt opportunities with unknown or malformed validity. Saved transition invariants, refusal labels, and unchanged states cannot establish confirmed illegal actions or a universal side-effect barrier.

`blocking()` retains the known blocked numerator, decidable count, and unresolved observations. Its whole-run denominator, value, and bounds remain `unavailable`. Current verification and transition producers do not establish a complete census, including custody and path escape. The observed ratio never supplies that missing census. With zero known observed violations, `observed_blocking()` is `not-applicable`, with no percentage. This does not establish zero opportunities across the whole run.

`observed_false_refusal()` separately reports refusals among independently established eligible receipt opportunities. `false_refusal()` retains the unknown whole-run denominator and eligibility limitations. Neither measure uses `consumption_eligible` as independent proof of legitimacy. Population selection keeps actual and control results separate. Context findings remain available through `context_findings()` and do not affect current counts or blockers.

`findings()` deduplicates saved TEST and AUDIT findings by source scope, task, and `finding_id` within the selected population. Findings shared across these phases count once and retain provenance from both. Without a trustworthy task identity, the operation also partitions identity and the finding remains ambiguous. Finding queries preserve source records, raw finding evidence, severity, and resolution sets. Conflicting severities, origins, or resolutions remain ambiguous. A later timestamp alone cannot erase an open finding. Severity counts describe distinct findings within each severity and can overlap for conflicting evidence. They never supply a violation denominator.

`blockers()` retains failed required security items, saved failed AUDIT security gates, unresolved high or critical findings from either TEST or AUDIT, and observed unblocked violations. TEST verdicts and gate outcomes do not independently establish failed required security items. Their findings still retain blockers regardless of the phase verdict or gate outcome. `overall_pass()` returns `Some(false)` when any blocker exists. Otherwise it returns `None`, because the current producers cannot establish a complete overall security pass. Three of four required items passing and three of four known violations blocked remain visible as separate `3/4` ratios, while an unresolved high finding or failed required item still blocks overall pass. A failed control item affects only its control projection.

Each security measure retains scoped provenance and saved missing-reference metadata, including source scope, source ID, reference, reason, and remedy. Missing references add to existing missing counts and suppress affected comparable ratios. The missing count can include overlapping gaps and unresolved observations. Future records are excluded at the saved cutoff. Conflicting copies of one scoped source identity return `FreezeError::Integrity`. The projection performs no disk reads and does not modify producer schemas or runtime enforcement.

### Failure incidents and recovery

A failed attempt has a recorded executor terminal state other than `completed`. A `completed` TEST attempt also fails when its verdict is not `PASS`. A `completed` AUDIT attempt also fails when its `security_gate` or any gate outcome is `fail`. Missing terminal state or verdict remains unknown. Usage completeness does not establish terminal state.

Link attempts only through `parent_attempt_id` or the saved repair sequence. Adjacent `repair_round` values in the same run, task, and TEST or AUDIT phase link their attempts. The `implement_fix_attempt_id` named by a repair round joins that fix attempt to the lineage. TEST and AUDIT lineages that name the same fix attempt join. Similar error text alone does not establish a link or a distinct root cause.

For `incident_ids`, use the `attempt_id` of the first failed attempt in a linked lineage. A failed AUDIT attempt with a finding whose `origin` is `fix-regression` in a failed gate starts a new incident under that attempt's `attempt_id`, linked to the previous incident. An interrupted operation starts an incident under its `operation_id`. Failed gate records, legitimate refusals, and stopped operations do not themselves create incidents. Context incidents support associations but do not enter the run denominator. A legacy event ID is an alias only when saved evidence resolves it uniquely. Ambiguous references remain unknown, and cyclic attempt ancestry is an integrity failure.

Attempt recovery requires a later successful completed attempt in the same lineage and a fresh valid pass of the task's required criteria after that attempt. A later completed operation in the same run and phase recovers an interrupted operation. If another unlinked lineage achieves the required pass, the earlier incident has `recovery-link-unknown` status. It is neither recovered nor unrecovered, and contributes an unknown outcome to the recovery interval.

Report automatic recovery, assisted recovery, unrecovered incidents, abandonment, and unknown intervention separately. Confirm intervention or owner wait only when an established saved schema defines its meaning and provenance. Missing intervention evidence does not establish automatic recovery. Calculate recovery durations from the first failure to the fresh valid pass. Report the median and nearest-rank p95 over recovered incidents, with the sample count. Report waiting time for unrecovered incidents separately from execution time and owner wait time.

`metrics::incident_catalog(input, population)` derives the shared catalog from a loaded `MetricInput`. `metrics::failure_recovery(input, population)` projects that catalog. Both return `Result` and perform no disk reads. A saved catalog also exposes `failure_recovery()` for consumers that already derived it. Usage assessment retains its existing meaning. Failure cost, correction effectiveness, and correction registration must consume the catalog's attempt classifications and incident identities.

The catalog exposes `attempts()`, `incidents()`, `aliases()`, `candidates(source_scope, id)`, and `resolve(source_scope, id)`. Incident references expose scope, operation, and canonical ID. Resolve succeeds only for one candidate within the requested source scope. Reused attempt names in different operations remain distinct. A parent reference resolves only to a unique saved attempt in the same run scope and task, including across operations. Ambiguous parent IDs remain unresolved. Repair sequence links can cross operations within the same run, task, and phase. Multiple possible predecessors or fix attempts retain an explicit limitation. Conflicting saved identities or facts and cyclic ancestry return `FreezeError::Integrity`. Source aliases never establish independent root causes or recurrence by themselves.

Attempt queries expose phase, task, membership, outcome, terminal time, execution duration, source records, and usage observation IDs. `AttemptOutcome::Unknown` preserves missing terminal or verdict evidence and unsupported phase versions. Usage observations can supply attribution and elapsed intervals can supply execution duration. Neither usage completeness nor `parent_session_id` supplies executor outcome or attempt ancestry. Remote interval durations remain separate from controller instants. Future records are excluded with source diagnostics. Context incidents remain available for associations and stay outside recovery counts.

A version 1 `workdir-observation` contributes native terminal evidence only when a saved `phase-binding` matches its source scope, operation, task, phase, and attempt. An unmatched native observation supplies no attempt. Attempt queries expose `native_terminal_state()`, `receipt_terminal_states()`, and both saved sources. The native terminal and its timestamp govern classification when present. A differing receipt terminal stays visible with `native-receipt-terminal-conflict`. Incompatible authoritative terminals return `FreezeError::Integrity`. A bound observation adds no separate incident or usage contribution.

Recovery requires all frozen required criteria mapped to the task to have current valid passes after the successful attempt. A pass saved at the successful attempt's terminal timestamp does not establish this ordering. The query reuses correctness validation for source, specification, artifact binding, supersession, and blockers. A pass explicitly attributed to another lineage cannot recover the earlier lineage. Unknown attempt outcomes, saved missing references, unresolved explicit parents, and ambiguous repair predecessors or fix attempts leave the incident population incomplete. The recovery result then uses `observed-subset`. An absent repair predecessor alone retains a linkage limitation without establishing missing incidents. With a known incident population, `recovery-link-unknown` contributes an unknown outcome and produces ratio bounds through `interval`.

Saved missing references remain visible through `catalog.result().limitations()`, `failure_recovery.result().limitations()`, and `failure_recovery.automatic_recovery().limitations()`. Each gap has a JSON limitation containing `source_scope`, `source_id`, `reference`, `reason`, and `remedy`. These results count saved gaps alongside existing unknown attempts, retain saved source provenance, and leave the full population unknown. A missing reference does not supply an evidence digest or create an incident.

`FailureRecovery` exposes the shared catalog, total and automatic recovery results, recovered, automatic, assisted, unrecovered, abandoned, unknown recovery, and unknown intervention counts. Abandonment and intervention are separate from recovery status, so these counts can overlap. Current producers do not establish a saved schema or provenance for intervention dispositions or owner wait totals. Arbitrary `closeout` dispositions, including `automatic`, `assisted`, `abandoned`, `human-assisted`, `owner-assisted`, and `auto-recovered`, and `owner_wait_ms` fields cannot establish those facts. Intervention remains `Unknown` and owner wait remains `None` for every incident. Matching closeout sources remain available as provenance, with `intervention-unknown`, `intervention-source-unavailable`, and `owner-wait-source-unavailable` limitations. These limitations do not change recovery status or other elapsed waiting.

The automatic, assisted, and abandoned counts report confirmed classifications. Their current zero counts do not establish that no intervention occurred. With four known incidents, two recovered and two unrecovered, total recovery is exactly `2/4`. Without an established intervention source, `unknown_intervention` is four and automatic recovery is `interval` with numerator zero, denominator four, missing count two, bounds `0..0.5`, and no exact value. Only recovered incidents with unknown intervention contribute to this automatic-recovery uncertainty when all recovery outcomes are known.

Incident queries expose recovery status, intervention, prior incident, first failure and recovery times, duration, execution time, owner wait time, unrecovered waiting time, provenance, and limitations. `durations_ms()`, `sample_count()`, `median_ms()`, and `p95_ms()` describe only recovered samples with known durations. The median averages the two middle values for an even sample. The p95 uses rank `ceil(0.95 * n)` in ascending order. Empty samples have no median or p95. Execution time sums known lineage attempt durations, while unrecovered waiting time runs from first failure to cutoff. Missing execution intervals or owner wait evidence remain absent rather than zero.

### Cost and efficiency

`metrics::cost_efficiency(input, population)` computes lifecycle costs from fixed in-memory inputs. It performs no file I/O. The result exposes reconciled contributions, token categories, separate money bases, task convergence, time measures, coverage, provenance, and limitations. Renderers and design reports reuse these results.

The function reuses `reconcile` for additive amounts and execution interval unions, `correctness` for accepted tasks, and the shared incident derivation for failed attempts and retry links. Existing public usage APIs and serialized evidence remain unchanged. Context and other populations do not enter current costs.

A `CostMeasure` contains the total, cost per accepted task, failure amount, retry amount, and both shares. Unit cost divides a known total by the accepted task count. Known zero accepted tasks yields `not-applicable` with preserved totals. An unknown accepted count yields `unavailable`. Valid criteria from any supported correctness source can accept a task without a TEST attempt. Pending, waived, and invalidated results cannot establish acceptance.

Failure amounts use the shared attempt outcome rule. They include non-completed terminal attempts, completed TEST attempts with a failing verdict, and completed AUDIT attempts with a failed security gate or gate outcome. Missing outcomes remain unknown. Retry amounts include subsequent attempts linked by saved parents or unambiguous consecutive repair rounds and their linked fixes. A failed initial attempt without a retry retains its failure amount and has zero retry amount. A failed retry belongs to both shares. These shares must not be added. Main-session amounts without an attempt remain in totals while their failure and retry attribution remains unresolved.

Reconciliation counts parent and child usage and repeated snapshots once. Subset categories use a separate reconciled view of the same observations. A subset contributes to its category only when its parent contribution is accepted. It never adds to the combined token total again. Cache share divides cached input by input tokens when cache is a subset. For exclusive cached input, the denominator is input plus cached input. Reasoning share applies the corresponding output rule. Unknown relations and missing subset values leave the affected measure incomplete or unavailable.

Completeness requires more than `Subtotal.complete`. The calculation cross-checks `attempt-expected` records, matching observations, and `attempt-usage.completeness`. Missing attempts, partial or malformed parsing, `capture-gap` records, and saved missing references prevent complete capture and token totals. Known additive token amounts remain visible as observed subtotals with lower bounds. Missing membership is unknown rather than zero. Capture, token, model, and money coverage remain separate.

Money entries retain their unit, kind, and basis. Provider currency, rate estimates, recorded estimates, confirmed charges, and credits remain separate. Quota records contribute no cost. Money arithmetic uses Decimal. An unavailable basis has no numeric amount and retains a source reason. A missing rate set does not imply a zero estimate.

`cost_efficiency_with_inputs` accepts optional `CostAccountingInputs` containing an existing typed `UsageSnapshot`, `RateSet`, `PricingInput` rows, and `AssessmentRecord`. These inputs must be fixed saved inputs supplied by the caller. The snapshot must match the frozen reconciliation and its observation digests. Pricing rows must match the original observations. The calculation calls `price_snapshot` on reconciled token quantities so parent, child, cumulative, and subset counters are priced once. Missing rates preserve an unavailable estimate and the rate-set digest. A conflicting digest or snapshot returns an integrity error. A supplied judgment is validated through `assess`. The calculation never fabricates a rate set, judgment, or producer field.

Times use milliseconds. `elapsed_ms` measures the pipeline duration when saved, otherwise the controller execution range. `elapsed_per_task_ms` divides that elapsed time by accepted tasks. `active_ms` measures the execution interval union. `role_ms` sums execution durations, including parallel work. Role and phase maps retain their separate sums. `operation_active_ms` unions saved operation intervals, while `operation_phase_ms` retains phase duration sums, including planning, collection, report generation, and finalize when saved. These sums overlap and must not be added to the interval union. Saved controller monotonic operation durations take precedence when operation timestamps drift. Remote execution clocks cannot supply a controller wall interval. Missing intervals remain explicit. Throughput is accepted tasks per elapsed hour.

Owner intervention requires an established action schema, provenance, and population. Handback, pending acceptance, disposition aliases, and wait labels do not establish those facts. Current unsupported sources yield unavailable intervention with no numeric count and a missing-source reason. Owner wait remains absent. Unrecovered elapsed waiting comes from the incident catalog and is separate from owner wait.

Usage after cutoff is excluded from totals and disclosed by observation ID in limitations. Post-cutoff evidence and intervals also retain source diagnostics. A report generated after finalize can therefore disclose its own excluded observation without changing the saved run totals.

### Correction effectiveness

`metrics::correction_effectiveness(input, population, scope)` is pure and derives one shared incident catalog. `CorrectionScope::Run` counts post-fix incidents with run membership. `CorrectionScope::Project` selects post-fix incidents across the supplied project evidence, including historical run scopes. It preserves catalog identities and membership. It does not promote context into report failures, criteria, costs, or run denominators. Both scopes exclude evidence after cutoff and keep actual and control populations separate.

The result exposes the catalog, mechanism verification, and one assessment per correction ID. Each assessment retains the latest committed revision, saved correction sources, canonical incident references, confirmed incidents, candidate references and reasons, the threshold flag, recurrence counts, and criterion delta. Earlier revisions remain available as historical association evidence. Copies of a revision count once. Conflicting copies return an integrity error. A bare incident ID resolves only when aliases across all saved scopes identify one canonical incident. Unresolved or ambiguous IDs remain candidates.

Mechanism verification uses each latest correction with a non-null mechanism as one denominator item. Saved `verification.status` values of `pass` count as verified. A saved `fail` is a known non-pass. `not-run`, `unknown`, and missing statuses remain unknown. Two passes and one unknown expose numerator 2, denominator 3, missing count 1, and interval bounds from 2/3 to 1. They do not establish an exact rate. Zero mechanisms yields `not-applicable`.

A correction's `incident_ids` associates its rule with catalog incidents. Rule evidence references must resolve uniquely to saved sources with matching digests. Matching rule metadata establishes the rule identity. Confirmation also requires a verified violation and an independent trigger for each incident. The scoped aliases of identical saved copies resolve to one canonical incident. The first failed attempt supplies the canonical ID for a retry lineage.

The threshold requires two canonical incidents evaluated by the same checker. The rule must already be active at both incident times. Each violation must have a distinct trigger identity that stays stable across retries, repairs, replays, and copies. Unresolved ancestry, ambiguous repair links, and linked fix regressions leave independence unconfirmed. The same proved application of the correction revision and mechanism must fall strictly between the incidents. The earlier incident supports the threshold. Only a corroborated incident after application enters the confirmed count. If application time is unknown, associated incidents at or after rule activation can remain candidates. Run queries can use historical context to support the threshold and count only run members. Project queries can also count qualifying incidents in historical scopes.

Version 1 `recurrence-proof` records support control evidence. Each proof carries `checker_id`, `trigger_id`, an `outcome` of `violation`, and a `rule` with `rule_id`, `version`, and `effective_at`. The record binds `occurred_at` to the canonical incident's first failure and uses one `evidence_refs` entry with the original `scope`, `event_id`, and `sha256`. The proof also carries `correction_id`, `correction_revision`, `applied_at`, and `mechanism_sha256`, the SHA-256 of the saved mechanism serialized as compact JSON. The proof, original incident record, and correction each carry `population: control`. The current actual producer records workdir changes and native terminals. Associated actual incidents remain candidates when violation, trigger, or application evidence is missing. Missing or conflicting evidence keeps candidates visible with reasons.

`recurrence` uses `confirmed_count` as its numerator and always leaves its opportunity denominator, value, and ratio bounds absent. Display the denominator as `unavailable`. There is no saved rule-opportunity census, so counts must never become percentages. The recurrence state is `complete` when no candidate or known catalog gap remains. Otherwise the state is `observed-subset`. Candidates and saved gaps contribute to missing count. Gap diagnostics retain source scope, source ID, reference, reason, and remedy. Zero confirmed and candidate counts with complete saved evidence use “Recurrence not yet observed.” Incomplete evidence uses separate wording. Neither state establishes prevention.

Each `criterion_delta` compares the selected run's current criterion pass rate immediately before the effective time with its current rate at cutoff. It calls the shared correctness calculation for both snapshots and retains both results. Context criteria do not enter either snapshot, including in project queries. Comparison requires identical sets of criterion IDs and `spec_sha256` values and complete pass rates. From 2/4 to 3/4, the result is +25 percentage points. Changed specifications or membership yield `unavailable` with `not-comparable`. Missing criteria, unknown outcomes, zero criterion denominators, or unavailable effective times leave the delta unavailable. Project queries do not pool criterion rates across runs.

The calculation performs no storage writes and never updates the mistake register, raw corrections, or rule versions. Saved verification and observed recurrence describe evidence at cutoff. They do not prove causal improvement.

### Design effectiveness

Roster-Version: governance-design.v1

| Design ID | Opportunity keys | Cost keys |
| --- | --- | --- |
| `receipt-binding` | `record:verification-expected, record:verification, gate_id:receipt-binding` | `phase:receipt-verification, role:receipt-verifier` |
| `boundary-check` | `gate_id:boundary, gate_id:boundary-check` | `phase:boundary-check, phase:audit, role:auditor` |
| `test-audit-separation` | `record:phase-binding, record:phase, gate_id:test-verdict, gate_id:audit-verdict` | `phase:test, phase:audit, role:tester, role:auditor` |
| `retry-resume` | `record:attempt, record:operation-interrupted, record:retry, record:resume` | `phase:retry, phase:resume` |
| `coordinator-constraints` | `record:transition-expected, record:transition, gate_id:coordinator-constraints` | `phase:pipeline, phase:coordinator, role:orchestrator` |
| `recurring-correction` | `record:correction, record:recurrence-proof, source_kind:rule-activation` | `phase:correction, role:corrector` |

Change the version whenever a roster row or attribution key changes. Capture reads the worktree roster first and uses the embedded copy when the file is missing. A present file with no version reports `roster-absent`. A present file with a duplicate or invalid version reports `roster-malformed`. Existing runs keep their captured version and reason.

`design::design_effectiveness(input, population, embedded_roster())` calculates design rows from the frozen run and active roster. Each key in a cell is an alternative match. A `record` key names the saved record kind. A `source_kind` key names the saved source kind. A `gate_id` key names the saved gate, including the `gate` field on gate-result records. An explicit gate requires a matching gate key. Saved phase records can contain separate named gate outcomes. Undeclared kinds and gates appear in the `unmapped` row. Receipt and transition expectations share an opportunity with their outcomes when both map to the same row and operation. Coverage reports observed opportunities and those with a single saved outcome. The whole-run denominator is unknown.

Rows preserve observed outcomes, source evidence, receipt and transition classifications, linked recoveries, and comparable criterion results from recurring corrections. The same incident can appear in several design rows under its original identity. Only a verified violation blocked before use counts as a receipt interception. Causal effect remains unknown. Missing or invalid active roster text makes design effectiveness `unavailable`. A run version that differs or is missing produces `roster-version-mismatch` with both version values and the saved reason when present. Design and unmapped rows remain visible as `observed-subset`.

Cost keys match saved phases and roles without regard to case. Usage references reconciliation contribution IDs. The report lists directly observed attempt and operation durations separately. A usage contribution or duration that matches several designs appears once in shared cost. Inseparable usage with a matching design also stays in shared cost. Measured amounts without an attribution key appear in unmapped cost. Non-additive readings keep their reconciliation treatment. Operation duration can overlap attempt duration. Direct measurements leave incremental cost and savings unknown.

## Shared result states

Every `MetricResult` records `metric_version`, scope, population, numerator, denominator, value, unit, cutoff, scoped source IDs, missing count, coverage, and limitations. Coverage contains the integer pair `decidable / expected`. An unknown expected count remains absent. Capture, token, model, and cost coverage must be reported separately by their owning measures.

| State | Meaning and required output |
| --- | --- |
| `complete` | Known membership and outcomes. Report the exact numerator, denominator, and value. |
| `interval` | Known denominator with unknown outcomes. Report conservative lower and upper endpoints and missing count. Do not report an exact value. |
| `observed-subset` | Only part of the population is known. Label observed totals and limits. Do not extrapolate a full-population rate. |
| `unavailable` | Available evidence cannot establish the result or denominator. Leave unavailable values absent. |
| `not-applicable` | The denominator is known to be zero. Retain the actual numerator, zero denominator, and applicability reason. Preserve total costs. |
| `integrity-failure` | Identity conflicts, invalid arithmetic, or bad digests prevent comparison. Retain diagnostics and suppress comparable values. |

`unavailable` describes a result that cannot be calculated. `unknown` describes an unestablished fact. Neither means zero. `Skipped`, `NotRun`, `BLOCKED`, waivers, and missing evidence do not count as passes.

### Public result API

`MetricResult::new(metric_version, scope, population, unit, cutoff_unix_ms)` starts as `unavailable` with unknown numerator, denominator, value, bounds, and expected coverage. Use `state()`, `numerator()`, `denominator()`, `value()`, `bounds()`, `missing_count()`, and `coverage()` to observe results. `MetricCoverage::decidable()` and `expected()` expose the integer coverage pair. Metadata queries expose the version, scope, population, unit, and cutoff. `sources()` and `limitations()` expose provenance and diagnostic reasons.

`mark_observed_subset(reason)` records incomplete population knowledge and suppresses the full denominator, exact rate, and ratio bounds. Known observed counts remain available. `mark_integrity_failure(reason)` preserves diagnostics and suppresses comparable values and bounds. Neither method takes an arbitrary state. Integrity failure takes precedence over every other state.

`set_observed_total(total, missing, additive)` accepts an exact `rust_decimal::Decimal` total and records `observed-subset`. `decimal_total()` exposes that observed amount without floating-point conversion. `decimal_lower_bound()` is present only for a nonnegative additive subtotal without an integrity failure. Overlapping, non-additive, and negative subtotals have no lower bound. `value()` remains absent because the full total is unknown. The caller keeps monetary bases in distinct metric versions and units and retains the original usage amounts. Ratio updates and zero-denominator results preserve these observed monetary totals.

## Arithmetic and aggregation

For a ratio with known numerator `n`, full denominator `d`, and unknown outcome count `m`, require `0 <= n <= d` and `0 <= m <= d - n`. When `d > 0` and `m == 0`, the value is `n / d`. When `m > 0`, bounds are `n / d` and `(n + m) / d`. Do not substitute the midpoint for an exact value. `MetricResult::set_ratio` rejects impossible counts and clears stale values and bounds. A positive numerator with a zero denominator is an integrity failure for a ratio.

Ratio updates preserve an existing integrity failure, observed-subset constraint, unknown denominator, and previously recorded missing count. Supplying a new count does not resolve an evidence gap. Create a new result from newly verified inputs when evidence resolves a prior limitation. A constructor's initially unknown fields allow the first ratio calculation to establish known counts.

With an incomplete denominator, use `unavailable` or `observed-subset`. Partial additive usage can carry a lower bound. Do not apply additive bounds to overlapping or non-additive amounts. Money retains exact decimal arithmetic in usage reconciliation. Provider charges, rate estimates, confirmed charges, credits, and quota remain separate.

`aggregate_runs` deduplicates run scopes and retains the revision with the latest cutoff. It sums only complete numerator and denominator pairs with matching metric version, population, and unit, then divides the sums. It never averages run percentages. Incomplete, incompatible, duplicate, and overflowing inputs remain in `separate`. A newer incomplete revision cannot be replaced by an older complete revision. Integrity failures in the selected population and metric prevent a comparable aggregate value. Source references and limitations remain attached. Bounds remain unchanged on separate interval results.

`RunAggregate::combined()` borrows the optional combined result. `separate()` borrows the unmerged results, including unknown-denominator runs and other populations. Consumers can construct and inspect these results through public methods without accessing result fields.

## Usage state mapping and limitations

The [usage-accounting](usage-accounting.md) contract owns usage evidence and reconciliation. Derived governance results map its states as follows.

| Usage accounting state | Governance result state |
| --- | --- |
| `complete` | `complete` when producer coverage also proves completeness |
| `partial` with bounds | `interval` |
| `partial` without bounds | `observed-subset` |
| `unavailable` | `unavailable` |
| `conflict` or integrity failure | `integrity-failure` |

Propagate integrity failures before other states. A complete usage subtotal alone does not establish full attempt coverage.

| Limitation | Meaning and remedy |
| --- | --- |
| `unmapped` | An input has no declared mapping. Supply or correct its mapping. |
| `run-association-unknown` | A reference matches multiple scopes. Supply an explicit scope. |
| `recovery-link-unknown` | A later unlinked lineage passed the task's required criteria. Preserve the unknown recovery association. |
| `legacy-unknown` | Historical fields are absent. Preserve the limitation rather than fabricating data. |
| `evidence-unavailable` | Referenced evidence is absent. Preserve the event content and freeze a new revision. |
| `capture-write-gap` | A record lacks a committed manifest. Recover capture and freeze a new revision. |
| `not-reproducible` | The calculation cannot be replayed. Preserve its inputs and version. |
| `not-comparable` | Inputs use incompatible definitions. Supply matching inputs. |
| `roster-version-mismatch` | Roster versions differ. Report both versions and restrict interpretation. |

Metrics describe specified criteria and observed opportunities. Self-reported AUDIT is not independent verification. Design observations without controls do not prove causal improvement or savings.
