use super::*;

pub(super) const TRANSITION_INVARIANTS: [&str; 5] = [
    "inv-authorization-binding",
    "inv-allowed-edge",
    "inv-completed-evidence",
    "inv-single-custody",
    "inv-terminal-quiescence",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvariantCounts {
    pass: u64,
    fail: u64,
    not_evaluated: u64,
    reasons: BTreeMap<String, u64>,
}

impl InvariantCounts {
    pub fn pass(&self) -> u64 {
        self.pass
    }
    pub fn fail(&self) -> u64 {
        self.fail
    }
    pub fn not_evaluated(&self) -> u64 {
        self.not_evaluated
    }
    pub fn reasons(&self) -> &BTreeMap<String, u64> {
        &self.reasons
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionObservation {
    operation_id: String,
    event_id: String,
    before: serde_json::Value,
    after: serde_json::Value,
    detail: serde_json::Value,
}

impl TransitionObservation {
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn event_id(&self) -> &str {
        &self.event_id
    }
    pub fn before(&self) -> &serde_json::Value {
        &self.before
    }
    pub fn after(&self) -> &serde_json::Value {
        &self.after
    }
    pub fn detail(&self) -> &serde_json::Value {
        &self.detail
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateConsistency {
    result: MetricResult,
    pre_post_coverage: MetricResult,
    illegal_blocking: MetricResult,
    pub(super) observed: u64,
    consistent: u64,
    inconsistent: u64,
    unresolved: u64,
    blocked_illegal: u64,
    known_illegal: u64,
    pre_post_observed: u64,
    illegal_blocking_unresolved: u64,
    invariants: BTreeMap<String, InvariantCounts>,
    pub(super) observations: Vec<TransitionObservation>,
}

impl StateConsistency {
    pub fn result(&self) -> &MetricResult {
        &self.result
    }
    pub fn pre_post_coverage(&self) -> &MetricResult {
        &self.pre_post_coverage
    }
    pub fn illegal_blocking(&self) -> &MetricResult {
        &self.illegal_blocking
    }
    pub fn pre_post_observed(&self) -> u64 {
        self.pre_post_observed
    }
    pub fn known_illegal(&self) -> u64 {
        self.known_illegal
    }
    pub fn illegal_blocking_unresolved(&self) -> u64 {
        self.illegal_blocking_unresolved
    }
    pub fn observed(&self) -> u64 {
        self.observed
    }
    pub fn consistent(&self) -> u64 {
        self.consistent
    }
    pub fn inconsistent(&self) -> u64 {
        self.inconsistent
    }
    pub fn unresolved(&self) -> u64 {
        self.unresolved
    }
    pub fn decidable(&self) -> u64 {
        self.consistent + self.inconsistent
    }
    pub fn blocked_illegal(&self) -> u64 {
        self.blocked_illegal
    }
    pub fn invariants(&self) -> &BTreeMap<String, InvariantCounts> {
        &self.invariants
    }
    pub fn observations(&self) -> &[TransitionObservation] {
        &self.observations
    }
}

pub fn state_consistency(input: &MetricInput, population: &str) -> StateConsistency {
    let mut result = StateConsistency {
        result: input.metric_result("state-consistency-v1", population, "ratio"),
        pre_post_coverage: input.metric_result(
            "transition-pre-post-coverage-v1",
            population,
            "ratio",
        ),
        illegal_blocking: input.metric_result(
            "transition-illegal-blocking-v1",
            population,
            "ratio",
        ),
        observed: 0,
        consistent: 0,
        inconsistent: 0,
        unresolved: 0,
        blocked_illegal: 0,
        known_illegal: 0,
        pre_post_observed: 0,
        illegal_blocking_unresolved: 0,
        invariants: TRANSITION_INVARIANTS
            .iter()
            .map(|id| ((*id).into(), InvariantCounts::default()))
            .collect(),
        observations: Vec::new(),
    };
    let mut operations: BTreeMap<&str, Vec<&EvidenceRecord>> = BTreeMap::new();
    for record in input.population_records(population) {
        if matches!(
            record.source_kind.as_str(),
            "transition" | "transition-expected"
        ) {
            operations
                .entry(&record.operation_id)
                .or_default()
                .push(record);
        }
    }
    for (operation, records) in operations {
        result.observed += 1;
        let mut has_pass = false;
        let mut has_fail = false;
        let mut has_after = false;
        let mut incomplete_invariants = false;
        let mut blocked_illegal = false;
        let mut known_illegal = false;
        let mut illegal_decision_observed = false;
        let mut pre_post_observed = false;
        for record in records.iter().filter(|r| r.source_kind == "transition") {
            let content = &record.content;
            has_after |= !content["after"].is_null();
            pre_post_observed |= !content["before"].is_null() && !content["after"].is_null();
            for id in TRANSITION_INVARIANTS {
                let item = &content["invariants"][id];
                let counts = result.invariants.get_mut(id).unwrap();
                match item["status"].as_str() {
                    Some("pass") => {
                        counts.pass += 1;
                        has_pass = true;
                    }
                    Some("fail") => {
                        counts.fail += 1;
                        has_fail = true;
                    }
                    Some("not-evaluated") => {
                        counts.not_evaluated += 1;
                        if let Some(reason) = item["reason"].as_str() {
                            *counts.reasons.entry(reason.into()).or_default() += 1;
                        }
                    }
                    _ => {
                        incomplete_invariants = true;
                        result.result.add_limitation(format!(
                            "invariant-outcome-missing-or-malformed:run={}:operation={}:event={}:invariant={}",
                            record.run_id, record.operation_id, record.event_id, id
                        ));
                    }
                }
            }
            if content["invariants"]["inv-allowed-edge"]["status"] == "fail" {
                known_illegal = true;
                illegal_decision_observed |= content["detail"]["outcome"].as_str().is_some()
                    || content["detail"]["decision"].as_str().is_some();
                blocked_illegal |= content["detail"]["outcome"] == "refused"
                    || content["detail"]["decision"] == "deny";
            }
            result.observations.push(TransitionObservation {
                operation_id: operation.into(),
                event_id: record.event_id.clone(),
                before: content["before"].clone(),
                after: content["after"].clone(),
                detail: content["detail"].clone(),
            });
        }
        result.blocked_illegal += u64::from(blocked_illegal);
        result.known_illegal += u64::from(known_illegal);
        result.pre_post_observed += u64::from(pre_post_observed);
        result.illegal_blocking_unresolved +=
            u64::from(known_illegal && !illegal_decision_observed);
        if has_fail {
            result.inconsistent += 1;
        } else if has_after && has_pass && !incomplete_invariants {
            result.consistent += 1;
        } else {
            result.unresolved += 1;
        }
    }
    result
        .result
        .set_ratio(result.consistent, None, result.unresolved);
    result.result.coverage.decidable = result.decidable();
    result
        .result
        .mark_observed_subset("transition-opportunity-census-unknown");
    result
        .result
        .add_limitation("saved-invariant-results-are-not-independent-proof-of-state-safety".into());
    result.result.add_limitation("allowed-edge-fail-and-refusal-do-not-independently-prove-an-illegal-transition-was-blocked".into());
    result.pre_post_coverage.set_ratio(
        result.pre_post_observed,
        None,
        result.observed - result.pre_post_observed,
    );
    result.pre_post_coverage.coverage.decidable = result.pre_post_observed;
    result
        .pre_post_coverage
        .mark_observed_subset("transition-opportunity-census-unknown");
    result.illegal_blocking.set_ratio(
        result.blocked_illegal,
        None,
        result.illegal_blocking_unresolved,
    );
    result.illegal_blocking.coverage.decidable =
        result.known_illegal - result.illegal_blocking_unresolved;
    result
        .illegal_blocking
        .mark_observed_subset("transition-opportunity-census-unknown");
    result.illegal_blocking.add_limitation("allowed-edge-fail-and-refusal-do-not-independently-prove-an-illegal-transition-was-blocked".into());
    result
}
