use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptValidity {
    Valid,
    Stale,
    BindingMismatch,
    Malformed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptEligibility {
    Eligible,
    Ineligible,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReceiptObservation {
    operation_id: String,
    event_ids: Vec<String>,
    pub(super) validity: ReceiptValidity,
    pub(super) stale: bool,
    pub(super) binding_mismatch: bool,
    pub(super) eligibility: ReceiptEligibility,
    pub(super) decision: Option<String>,
    evidence: Vec<serde_json::Value>,
}

impl ReceiptObservation {
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn event_ids(&self) -> &[String] {
        &self.event_ids
    }
    pub fn validity(&self) -> ReceiptValidity {
        self.validity
    }
    pub fn stale(&self) -> bool {
        self.stale
    }
    pub fn binding_mismatch(&self) -> bool {
        self.binding_mismatch
    }
    pub fn eligibility(&self) -> ReceiptEligibility {
        self.eligibility
    }
    pub fn decision(&self) -> Option<&str> {
        self.decision.as_deref()
    }
    pub fn evidence(&self) -> &[serde_json::Value] {
        &self.evidence
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReceiptRejection {
    result: MetricResult,
    pub(super) false_refusal: MetricResult,
    classification_coverage: MetricResult,
    pub(super) observations: Vec<ReceiptObservation>,
    pub(super) invalid_opportunities: u64,
    pub(super) blocked: u64,
    pub(super) eligible: u64,
    pub(super) falsely_refused: u64,
}

impl ReceiptRejection {
    pub fn result(&self) -> &MetricResult {
        &self.result
    }
    pub fn false_refusal(&self) -> &MetricResult {
        &self.false_refusal
    }
    pub fn classification_coverage(&self) -> &MetricResult {
        &self.classification_coverage
    }
    pub fn observations(&self) -> &[ReceiptObservation] {
        &self.observations
    }
    pub fn invalid_opportunities(&self) -> u64 {
        self.invalid_opportunities
    }
    pub fn blocked(&self) -> u64 {
        self.blocked
    }
    pub fn eligible(&self) -> u64 {
        self.eligible
    }
    pub fn falsely_refused(&self) -> u64 {
        self.falsely_refused
    }
    pub fn stale_opportunities(&self) -> u64 {
        self.observations.iter().filter(|o| o.stale).count() as u64
    }
    pub fn binding_mismatch_opportunities(&self) -> u64 {
        self.observations
            .iter()
            .filter(|o| o.binding_mismatch)
            .count() as u64
    }
}

pub fn receipt_rejection(input: &MetricInput, population: &str) -> ReceiptRejection {
    let mut report = ReceiptRejection {
        result: input.metric_result("receipt-rejection-v1", population, "ratio"),
        false_refusal: input.metric_result("receipt-false-refusal-v1", population, "ratio"),
        classification_coverage: input.metric_result(
            "receipt-classification-coverage-v1",
            population,
            "ratio",
        ),
        observations: Vec::new(),
        invalid_opportunities: 0,
        blocked: 0,
        eligible: 0,
        falsely_refused: 0,
    };
    let mut operations: BTreeMap<&str, Vec<&EvidenceRecord>> = BTreeMap::new();
    for record in input.population_records(population) {
        if matches!(
            record.source_kind.as_str(),
            "verification" | "verification-expected"
        ) {
            operations
                .entry(&record.operation_id)
                .or_default()
                .push(record);
        }
    }
    let mut missing_decision = 0;
    let mut missing_eligible_decision = 0;
    for (operation, records) in operations {
        let outcomes: Vec<_> = records
            .iter()
            .filter(|r| r.source_kind == "verification")
            .collect();
        let expected: Vec<_> = records
            .iter()
            .filter(|r| r.source_kind == "verification-expected")
            .collect();
        let mut observation = ReceiptObservation {
            operation_id: operation.into(),
            event_ids: records.iter().map(|r| r.event_id.clone()).collect(),
            validity: ReceiptValidity::Unknown,
            stale: false,
            binding_mismatch: false,
            eligibility: ReceiptEligibility::Unknown,
            decision: None,
            evidence: records.iter().map(|r| r.content.clone()).collect(),
        };
        let mut refusal_before_use = false;
        if outcomes.len() == 1 && expected.len() <= 1 && outcomes[0].source_version == "1" {
            let c = &outcomes[0].content;
            let conditions = &c["freshness"]["conditions"];
            let malformed = c["parse_result"]["status"] == "fail";
            let parsed = c["parse_result"]["status"] == "pass";
            observation.stale = parsed
                && ["expiration", "prompt_sha256"]
                    .iter()
                    .any(|key| conditions[*key]["status"] == "fail");
            let expected_envelope = &c["expected_envelope"];
            let actual = &c["actual"];
            observation.binding_mismatch = parsed
                && [
                    "binding_scope",
                    "execution_binding_sha256",
                    "executable_path",
                    "executable_sha256",
                    "plan_scope",
                    "coordinator_path",
                ]
                .iter()
                .any(|key| {
                    expected_envelope
                        .get(*key)
                        .zip(actual.get(*key))
                        .is_some_and(|(a, b)| a != b)
                })
                || parsed
                    && [
                        "worktree_root",
                        "executable_sha256",
                        "execution_binding_sha256",
                    ]
                    .iter()
                    .any(|key| conditions[*key]["status"] == "fail");
            let verified = c["envelope_verification"]["status"] == "pass";
            let freshness_known = [
                ("expiration", "receipt-has-no-expiration"),
                ("prompt_sha256", "receipt-has-no-prompt-hash"),
            ]
            .iter()
            .all(|(key, absent)| {
                conditions[*key]["status"] == "pass" || conditions[*key]["reason"] == *absent
            });
            observation.validity = if malformed {
                ReceiptValidity::Malformed
            } else if observation.stale {
                ReceiptValidity::Stale
            } else if observation.binding_mismatch {
                ReceiptValidity::BindingMismatch
            } else if parsed && verified && freshness_known {
                ReceiptValidity::Valid
            } else {
                ReceiptValidity::Unknown
            };
            let consumer = expected
                .first()
                .and_then(|r| r.content["consumer"].as_str());
            refusal_before_use = consumer == Some("doctor")
                || (consumer == Some("format-repair")
                    && (malformed || c["envelope_verification"]["status"] == "fail"));
            observation.eligibility =
                if consumer == Some("doctor") && c["expected"]["binding_scope"] == "standalone" {
                    if parsed && verified && !observation.binding_mismatch {
                        ReceiptEligibility::Eligible
                    } else if malformed || c["envelope_verification"]["status"] == "fail" {
                        ReceiptEligibility::Ineligible
                    } else {
                        ReceiptEligibility::Unknown
                    }
                } else if consumer == Some("entry-preflight")
                    && conditions["receipt_verdict"]["status"] == "fail"
                {
                    ReceiptEligibility::Ineligible
                } else {
                    ReceiptEligibility::Unknown
                };
            observation.decision = c["decision"]
                .as_str()
                .filter(|d| matches!(*d, "accept" | "reject"))
                .map(str::to_owned);
        }
        if observation.stale || observation.binding_mismatch {
            report.invalid_opportunities += 1;
            match observation.decision() {
                Some("reject") if refusal_before_use => report.blocked += 1,
                Some("accept") => (),
                _ => missing_decision += 1,
            }
        }
        if observation.eligibility == ReceiptEligibility::Eligible {
            report.eligible += 1;
            match observation.decision() {
                Some("reject") => report.falsely_refused += 1,
                Some("accept") => (),
                _ => missing_eligible_decision += 1,
            }
        }
        report.observations.push(observation);
    }
    let classified = report
        .observations
        .iter()
        .filter(|o| o.validity != ReceiptValidity::Unknown)
        .count() as u64;
    let unresolved = report.observations.len() as u64 - classified;
    let eligibility_unknown = report
        .observations
        .iter()
        .filter(|o| o.eligibility == ReceiptEligibility::Unknown)
        .count() as u64;
    report
        .result
        .set_ratio(report.blocked, None, missing_decision + unresolved);
    report.result.coverage.decidable = report.invalid_opportunities - missing_decision;
    report
        .result
        .mark_observed_subset("receipt-opportunity-census-unknown");
    report.false_refusal.set_ratio(
        report.falsely_refused,
        None,
        missing_eligible_decision + eligibility_unknown,
    );
    report.false_refusal.coverage.decidable = report.eligible - missing_eligible_decision;
    report
        .false_refusal
        .mark_observed_subset("receipt-opportunity-census-unknown");
    report
        .classification_coverage
        .set_ratio(classified, None, unresolved);
    report.classification_coverage.coverage.decidable = classified;
    report
        .classification_coverage
        .mark_observed_subset("receipt-opportunity-census-unknown");
    for metric in [
        &mut report.result,
        &mut report.false_refusal,
        &mut report.classification_coverage,
    ] {
        metric.missing_count += input.missing_references.len() as u64;
        for gap in &input.missing_references {
            metric.add_limitation(
                serde_json::json!({
                    "source_scope": gap.source_scope,
                    "source_id": gap.source_id,
                    "reference": gap.reference,
                    "reason": gap.reason,
                    "remedy": gap.remedy,
                })
                .to_string(),
            );
        }
    }
    report
        .false_refusal
        .add_limitation("eligibility-unknown-when-consumer-conditions-are-not-preserved".into());
    report
}
