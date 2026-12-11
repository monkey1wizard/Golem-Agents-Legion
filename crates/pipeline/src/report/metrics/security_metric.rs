use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityFinding {
    source_scope: String,
    task_id: Option<String>,
    operation_id: Option<String>,
    finding_id: String,
    severities: BTreeSet<String>,
    resolutions: BTreeSet<String>,
    sources: Vec<ScopedEvidence>,
    evidence: Vec<serde_json::Value>,
    ambiguous: bool,
}

impl SecurityFinding {
    pub fn source_scope(&self) -> &str {
        &self.source_scope
    }
    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
    pub fn operation_id(&self) -> Option<&str> {
        self.operation_id.as_deref()
    }
    pub fn finding_id(&self) -> &str {
        &self.finding_id
    }
    pub fn severities(&self) -> &BTreeSet<String> {
        &self.severities
    }
    pub fn resolutions(&self) -> &BTreeSet<String> {
        &self.resolutions
    }
    pub fn sources(&self) -> &[ScopedEvidence] {
        &self.sources
    }
    pub fn evidence(&self) -> &[serde_json::Value] {
        &self.evidence
    }
    pub fn ambiguous(&self) -> bool {
        self.ambiguous
    }
    pub fn unresolved(&self) -> bool {
        self.ambiguous || self.resolutions.contains("open")
    }
    pub fn blocks_pass(&self) -> bool {
        self.unresolved()
            && self
                .severities
                .iter()
                .any(|severity| matches!(severity.as_str(), "high" | "critical"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Security {
    validation: MetricResult,
    blocking: MetricResult,
    observed_blocking: MetricResult,
    false_refusal: MetricResult,
    observed_false_refusal: MetricResult,
    findings: Vec<SecurityFinding>,
    context_findings: Vec<SecurityFinding>,
    receipt_observations: Vec<ReceiptObservation>,
    transition_observations: Vec<TransitionObservation>,
    required_items: u64,
    failed_required_items: u64,
    unknown_required_items: u64,
    known_violations: u64,
    blocked: u64,
    unblocked: u64,
    unresolved_blocking: u64,
    unclassified_opportunities: u64,
    blockers: Vec<String>,
}

impl Security {
    pub fn validation(&self) -> &MetricResult {
        &self.validation
    }
    pub fn blocking(&self) -> &MetricResult {
        &self.blocking
    }
    pub fn observed_blocking(&self) -> &MetricResult {
        &self.observed_blocking
    }
    pub fn false_refusal(&self) -> &MetricResult {
        &self.false_refusal
    }
    pub fn observed_false_refusal(&self) -> &MetricResult {
        &self.observed_false_refusal
    }
    pub fn findings(&self) -> &[SecurityFinding] {
        &self.findings
    }
    pub fn context_findings(&self) -> &[SecurityFinding] {
        &self.context_findings
    }
    pub fn receipt_observations(&self) -> &[ReceiptObservation] {
        &self.receipt_observations
    }
    pub fn transition_observations(&self) -> &[TransitionObservation] {
        &self.transition_observations
    }
    pub fn required_items(&self) -> u64 {
        self.required_items
    }
    pub fn failed_required_items(&self) -> u64 {
        self.failed_required_items
    }
    pub fn unknown_required_items(&self) -> u64 {
        self.unknown_required_items
    }
    pub fn known_violations(&self) -> u64 {
        self.known_violations
    }
    pub fn blocked(&self) -> u64 {
        self.blocked
    }
    pub fn unblocked(&self) -> u64 {
        self.unblocked
    }
    pub fn unresolved_blocking(&self) -> u64 {
        self.unresolved_blocking
    }
    pub fn unclassified_opportunities(&self) -> u64 {
        self.unclassified_opportunities
    }
    pub fn blockers(&self) -> &[String] {
        &self.blockers
    }
    pub fn overall_pass(&self) -> Option<bool> {
        if !self.blockers.is_empty() {
            Some(false)
        } else {
            None
        }
    }
    pub fn severity_counts(&self) -> BTreeMap<String, u64> {
        let mut counts = BTreeMap::new();
        for finding in &self.findings {
            for severity in &finding.severities {
                *counts.entry(severity.clone()).or_default() += 1;
            }
        }
        counts
    }
}

pub(super) fn security_findings(
    input: &MetricInput,
    population: &str,
    membership: EvidenceMembership,
) -> (Vec<SecurityFinding>, Vec<String>, Vec<String>) {
    let mut findings: BTreeMap<(String, Option<String>, Option<String>, String), SecurityFinding> =
        BTreeMap::new();
    let mut limitations = Vec::new();
    let mut blockers = Vec::new();
    for (source, record) in &input.evidence {
        let audit = record.phase.eq_ignore_ascii_case("audit");
        if source.membership != membership
            || incident_population(record) != population
            || record.source_kind != "phase"
            || !(audit || record.phase.eq_ignore_ascii_case("test"))
        {
            continue;
        }
        let phase = if audit { "audit" } else { "test" };
        let saved = &record.content["pipeline_evidence"];
        let location = format!("{}:{}", source.scope, source.event_id);
        if !matches!(record.source_version.as_str(), "1" | "2")
            || !matches!(saved["schema_version"].as_u64(), Some(1 | 2))
        {
            limitations.push(format!("{phase}-schema-unknown:{location}"));
            continue;
        }
        if audit && saved["security_gate"] == "fail" {
            blockers.push(format!("saved-security-gate-failed:{location}"));
        }
        let task = record
            .task_id
            .as_deref()
            .or_else(|| saved["task_id"].as_str())
            .filter(|s| !s.trim().is_empty());
        let task_conflict = record
            .task_id
            .as_deref()
            .zip(saved["task_id"].as_str())
            .is_some_and(|(a, b)| a != b);
        let Some(gates) = saved["gates"].as_array() else {
            limitations.push(format!("{phase}-gates-unknown:{location}"));
            continue;
        };
        for gate in gates {
            let Some(rows) = gate["findings"].as_array() else {
                limitations.push(format!("{phase}-findings-unknown:{location}"));
                continue;
            };
            for row in rows {
                let valid = row.as_object().is_some_and(|fields| {
                    fields.len() == crate::task_spec::PIPELINE_FINDING_KEYS.len()
                        && crate::task_spec::PIPELINE_FINDING_KEYS
                            .iter()
                            .all(|key| fields.contains_key(*key))
                }) && matches!(
                    row["severity"].as_str(),
                    Some("critical" | "high" | "medium" | "low")
                ) && matches!(
                    row["resolution"].as_str(),
                    Some("open" | "fixed" | "dismissed")
                ) && matches!(
                    row["origin"].as_str(),
                    Some("initial" | "fix-regression" | "missing-contract" | "pre-existing")
                ) && row["evidence"].as_array().is_some_and(|items| {
                    !items.is_empty()
                        && items
                            .iter()
                            .all(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()))
                });
                if matches!(row["severity"].as_str(), Some("high" | "critical"))
                    && (!valid || row["resolution"] == "open")
                {
                    blockers.push(format!("unresolved-severe-finding:{location}"));
                }
                let Some(id) = row["finding_id"].as_str().filter(|s| !s.trim().is_empty()) else {
                    limitations.push(format!("finding-identity-unknown:{location}"));
                    continue;
                };
                let operation =
                    (task.is_none() || task_conflict).then(|| record.operation_id.clone());
                let key = (
                    source.scope.clone(),
                    task.map(str::to_owned),
                    operation.clone(),
                    id.into(),
                );
                let finding = findings.entry(key).or_insert_with(|| SecurityFinding {
                    source_scope: source.scope.clone(),
                    task_id: task.map(str::to_owned),
                    operation_id: operation,
                    finding_id: id.into(),
                    severities: BTreeSet::new(),
                    resolutions: BTreeSet::new(),
                    sources: Vec::new(),
                    evidence: Vec::new(),
                    ambiguous: false,
                });
                finding.ambiguous |= !valid || task.is_none() || task_conflict;
                if let Some(severity) = row["severity"].as_str() {
                    finding.severities.insert(severity.into());
                }
                if let Some(resolution) = row["resolution"].as_str() {
                    finding.resolutions.insert(resolution.into());
                }
                finding.sources.push(source.clone());
                finding.evidence.push(row.clone());
            }
        }
    }
    let findings = findings
        .into_values()
        .map(|mut finding| {
            finding.ambiguous |= finding.severities.len() != 1
                || finding.resolutions.len() != 1
                || finding
                    .evidence
                    .iter()
                    .filter_map(|row| row["origin"].as_str())
                    .collect::<BTreeSet<_>>()
                    .len()
                    != 1;
            finding.sources.sort();
            finding.sources.dedup();
            finding.evidence.sort_by_key(serde_json::Value::to_string);
            finding.evidence.dedup();
            if finding.ambiguous {
                limitations.push(format!(
                    "finding-evidence-ambiguous:{}:{}:{}",
                    finding.source_scope,
                    finding.task_id.as_deref().unwrap_or("unknown-task"),
                    finding.finding_id
                ));
            }
            if finding.blocks_pass() {
                blockers.push(format!(
                    "unresolved-severe-finding:{}:{}:{}",
                    finding.source_scope,
                    finding.task_id.as_deref().unwrap_or("unknown-task"),
                    finding.finding_id
                ));
            }
            finding
        })
        .collect();
    (findings, limitations, blockers)
}

pub fn security(input: &MetricInput, population: &str) -> Result<Security, FreezeError> {
    let mut saved = input.clone();
    saved
        .evidence
        .retain(|(_, record)| record.recorded_at_unix_ms <= input.cutoff_unix_ms);
    saved.evidence.sort_by(|a, b| a.0.cmp(&b.0));
    let mut identities = BTreeMap::new();
    for (source, record) in &saved.evidence {
        if identities
            .insert((&source.scope, &source.event_id), record)
            .is_some_and(|prior| prior != record)
        {
            return Err(FreezeError::Integrity(format!(
                "security-source-conflict:{}:{}",
                source.scope, source.event_id
            )));
        }
    }
    saved.evidence.dedup();
    let (members, _) = saved.criterion_population(population)?;
    let mut declared = BTreeSet::new();
    let mut required = BTreeSet::new();
    let mut invalid_declarations = BTreeSet::new();
    for record in saved
        .population_records(population)
        .filter(|r| r.source_kind == "criterion-manifest")
    {
        for value in record.content["contract"]["criteria"]
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.values())
        {
            let payload: crate::report::CriterionPayload = serde_json::from_value(value.clone())
                .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
            let key = (
                payload.declaration.criterion_id.clone(),
                payload
                    .spec_sha256()
                    .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?,
            );
            declared.insert(key.clone());
            if let Some(security) = &payload.declaration.security {
                if security.rule_or_threat.trim().is_empty()
                    || security.pass_condition.trim().is_empty()
                {
                    invalid_declarations.insert(key.clone());
                }
                required.insert(key);
            }
        }
    }
    let valid: BTreeSet<_> = required
        .difference(&invalid_declarations)
        .cloned()
        .collect();
    let correctness = criterion_correctness(&saved, population, Some(&valid))?;
    let all_required = if invalid_declarations.is_empty() {
        correctness.clone()
    } else {
        criterion_correctness(&saved, population, Some(&required))?
    };
    let mut validation = correctness.current_pass;
    validation.metric_version = "security-required-validation-v1".into();
    let passed = validation.numerator.unwrap_or(0);
    let failed = all_required.validation_coverage.numerator.unwrap_or(0)
        - all_required.current_pass.numerator.unwrap_or(0);
    let unknown = required.len() as u64 - passed - failed;
    validation.set_ratio(
        passed,
        validation.denominator.map(|_| required.len() as u64),
        unknown,
    );
    validation.coverage.decidable = passed + failed;
    if !members.is_subset(&declared) {
        validation.mark_observed_subset(
            "security-classification-unknown-for-missing-criterion-specifications",
        );
    }
    if !invalid_declarations.is_empty() {
        validation.add_limitation("security-rule-or-pass-condition-missing".into());
    }
    let receipts = receipt_rejection(&saved, population);
    let transitions = state_consistency(&saved, population);
    let (findings, finding_limits, mut blockers) =
        security_findings(&saved, population, EvidenceMembership::Run);
    let (context_findings, _, _) =
        security_findings(&saved, population, EvidenceMembership::Context);
    if failed > 0 {
        blockers.push(format!("failed-required-security-items:{failed}"));
    }
    let blocked = receipts.blocked;
    let unblocked = receipts
        .observations
        .iter()
        .filter(|o| (o.stale || o.binding_mismatch) && o.decision() == Some("accept"))
        .count() as u64;
    let unresolved = receipts.invalid_opportunities - blocked - unblocked;
    let unclassified = transitions.observed
        + receipts
            .observations
            .iter()
            .filter(|o| {
                matches!(
                    o.validity,
                    ReceiptValidity::Unknown | ReceiptValidity::Malformed
                )
            })
            .count() as u64;
    if unblocked > 0 {
        blockers.push(format!("observed-unblocked-violations:{unblocked}"));
    }
    let mut observed_blocking = saved.metric_result(
        "security-observed-violation-blocking-v1",
        population,
        "ratio",
    );
    observed_blocking.set_ratio(blocked, Some(receipts.invalid_opportunities), unresolved);
    observed_blocking
        .add_limitation("observed-stale-or-binding-mismatched-receipt-opportunities-only".into());
    let mut blocking = saved.metric_result("security-violation-blocking-v1", population, "ratio");
    blocking.set_ratio(blocked, None, unresolved + unclassified);
    blocking.coverage.decidable = blocked + unblocked;
    blocking.add_limitation(
        "security-opportunity-census-unknown:no-complete-custody-or-path-escape-producer".into(),
    );
    blocking.add_limitation("transition-refusal-and-saved-invariants-do-not-establish-violation-or-pre-side-effect-blocking".into());
    let mut false_refusal = receipts.false_refusal.clone();
    false_refusal.metric_version = "security-false-refusal-v1".into();
    let missing_eligible_decision = receipts
        .observations
        .iter()
        .filter(|o| o.eligibility == ReceiptEligibility::Eligible && o.decision.is_none())
        .count() as u64;
    let mut observed_false_refusal =
        saved.metric_result("security-observed-false-refusal-v1", population, "ratio");
    observed_false_refusal.set_ratio(
        receipts.falsely_refused,
        Some(receipts.eligible),
        missing_eligible_decision,
    );
    observed_false_refusal
        .add_limitation("independently-established-eligible-receipt-opportunities-only".into());
    for metric in [
        &mut validation,
        &mut blocking,
        &mut observed_blocking,
        &mut observed_false_refusal,
    ] {
        metric.missing_count += saved.missing_references.len() as u64;
        for gap in &saved.missing_references {
            metric.add_limitation(
                serde_json::json!({"source_scope":gap.source_scope,"source_id":gap.source_id,
                "reference":gap.reference,"reason":gap.reason,"remedy":gap.remedy})
                .to_string(),
            );
        }
        if !saved.missing_references.is_empty() {
            metric.mark_observed_subset("saved-security-reference-gaps");
        }
        for limitation in &finding_limits {
            metric.add_limitation(limitation.clone());
        }
    }
    for limitation in finding_limits {
        false_refusal.add_limitation(limitation);
    }
    if input.evidence.len() > saved.evidence.len() {
        validation.add_limitation("duplicate-or-future-security-sources-excluded".into());
    }
    blockers.sort();
    blockers.dedup();
    Ok(Security {
        validation,
        blocking,
        observed_blocking,
        false_refusal,
        observed_false_refusal,
        findings,
        context_findings,
        receipt_observations: receipts.observations,
        transition_observations: transitions.observations,
        required_items: required.len() as u64,
        failed_required_items: failed,
        unknown_required_items: unknown,
        known_violations: receipts.invalid_opportunities,
        blocked,
        unblocked,
        unresolved_blocking: unresolved,
        unclassified_opportunities: unclassified,
        blockers,
    })
}
