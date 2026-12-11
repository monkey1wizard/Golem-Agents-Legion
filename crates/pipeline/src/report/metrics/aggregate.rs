use super::*;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum MetricState {
    Complete,
    Interval,
    ObservedSubset,
    Unavailable,
    NotApplicable,
    IntegrityFailure,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetricInput {
    pub run_id: String,
    pub cutoff_unix_ms: u64,
    pub evidence: Vec<(ScopedEvidence, EvidenceRecord)>,
    pub observations: Vec<crate::usage::ObservationRecord>,
    pub intervals: Vec<crate::usage::ElapsedInterval>,
    pub usage_evidence_ids: BTreeMap<String, String>,
    pub snapshot_ids: BTreeMap<String, String>,
    pub missing_references: Vec<crate::report::MissingReference>,
}

impl MetricInput {
    pub fn from_frozen(frozen: &FrozenInputs) -> Result<Self, FreezeError> {
        frozen.validate_records()?;
        let records: BTreeMap<_, _> = frozen
            .records
            .iter()
            .map(|record| ((&record.run_id, &record.event_id), record))
            .collect();
        let mut evidence = Vec::new();
        for entry in &frozen.scoped_evidence {
            let record = records
                .get(&(&entry.scope, &entry.event_id))
                .ok_or_else(|| FreezeError::Integrity(entry.event_id.clone()))?;
            evidence.push((entry.clone(), (*record).clone()));
        }
        evidence.sort_by(|a, b| (&a.0.scope, &a.0.event_id).cmp(&(&b.0.scope, &b.0.event_id)));
        let mut observations = BTreeMap::new();
        for observation in &frozen.observations {
            if observations
                .insert(observation.observation_id.clone(), observation.clone())
                .is_some_and(|prior| prior != *observation)
            {
                return Err(FreezeError::Integrity(observation.observation_id.clone()));
            }
        }
        let mut intervals = BTreeMap::new();
        for interval in &frozen.intervals {
            if intervals
                .insert(interval.attempt_id.clone(), interval.clone())
                .is_some_and(|prior| prior != *interval)
            {
                return Err(FreezeError::Integrity(interval.attempt_id.clone()));
            }
        }
        let mut missing_references = frozen.missing_references.clone();
        missing_references.sort_by(|a, b| {
            (&a.source_scope, &a.source_id, &a.reference, &a.reason).cmp(&(
                &b.source_scope,
                &b.source_id,
                &b.reference,
                &b.reason,
            ))
        });
        missing_references.dedup();
        Ok(Self {
            run_id: frozen.run_id.clone(),
            cutoff_unix_ms: frozen.cutoff_unix_ms,
            evidence,
            observations: observations.into_values().collect(),
            intervals: intervals.into_values().collect(),
            usage_evidence_ids: frozen.usage_evidence_ids.clone(),
            snapshot_ids: frozen.snapshot_ids.clone(),
            missing_references,
        })
    }

    pub fn run_records(&self) -> impl Iterator<Item = &EvidenceRecord> {
        let mut seen = std::collections::BTreeSet::new();
        self.evidence
            .iter()
            .filter(move |(entry, record)| {
                entry.membership == EvidenceMembership::Run
                    && seen.insert((&record.operation_id, &record.source_kind, &record.event_id))
            })
            .map(|(_, record)| record)
    }

    pub fn population_records<'a>(
        &'a self,
        population: &'a str,
    ) -> impl Iterator<Item = &'a EvidenceRecord> {
        self.run_records().filter(move |record| {
            record
                .content
                .get("population")
                .and_then(|value| value.as_str())
                .unwrap_or("actual")
                == population
        })
    }

    pub fn criterion_membership(
        &self,
        population: &str,
    ) -> Result<BTreeSet<(String, String)>, FreezeError> {
        self.criterion_population(population)
            .map(|(members, _)| members)
    }

    pub fn population_coverage(&self, population: &str) -> Result<MetricCoverage, FreezeError> {
        let (members, complete) = self.criterion_population(population)?;
        let count = members.len() as u64;
        Ok(MetricCoverage {
            decidable: count,
            expected: complete.then_some(count),
        })
    }

    pub(super) fn criterion_population(
        &self,
        population: &str,
    ) -> Result<(BTreeSet<(String, String)>, bool), FreezeError> {
        let mut members = BTreeSet::new();
        let mut declared = BTreeSet::new();
        let mut has_manifest = false;
        for record in self.population_records(population) {
            match record.source_kind.as_str() {
                "criterion-membership" => {
                    let bindings: Vec<crate::report::CriterionBinding> =
                        serde_json::from_value(record.content["bindings"].clone())
                            .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
                    for binding in bindings {
                        if binding.criterion_id.is_empty() || binding.spec_sha256.is_empty() {
                            return Err(FreezeError::Integrity(record.event_id.clone()));
                        }
                        members.insert((binding.criterion_id, binding.spec_sha256));
                    }
                }
                "criterion-manifest" => {
                    let contract = &record.content["contract"];
                    let digest = crate::usage::digest_bytes(
                        &serde_json::to_vec(contract)
                            .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?,
                    );
                    if contract["schema_version"] != 1
                        || record.content["membership_sha256"].as_str() != Some(digest.as_str())
                    {
                        return Err(FreezeError::Integrity(record.event_id.clone()));
                    }
                    let criteria = contract["criteria"]
                        .as_object()
                        .ok_or_else(|| FreezeError::Integrity(record.event_id.clone()))?;
                    for (id, payload) in criteria {
                        let payload: crate::report::CriterionPayload =
                            serde_json::from_value(payload.clone())
                                .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
                        if payload.schema_version != 1
                            || id.is_empty()
                            || payload.declaration.criterion_id != *id
                        {
                            return Err(FreezeError::Integrity(record.event_id.clone()));
                        }
                        let spec = payload
                            .spec_sha256()
                            .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
                        declared.insert((id.clone(), spec));
                    }
                    has_manifest = true;
                }
                _ => {}
            }
        }
        let complete =
            has_manifest && members.is_subset(&declared) && self.missing_references.is_empty();
        members.extend(declared);
        Ok((members, complete))
    }

    pub fn opportunity_coverage(&self, population: &str, source_kind: &str) -> MetricCoverage {
        let operations: BTreeSet<_> = self
            .population_records(population)
            .filter(|record| {
                record.source_kind == source_kind
                    || (source_kind == "verification"
                        && record.source_kind == "verification-expected")
                    || (source_kind == "transition" && record.source_kind == "transition-expected")
            })
            .map(|record| &record.operation_id)
            .collect();
        MetricCoverage {
            decidable: operations.len() as u64,
            expected: None,
        }
    }

    pub fn metric_result(
        &self,
        metric_version: &str,
        population: &str,
        unit: &str,
    ) -> MetricResult {
        let mut result = MetricResult::new(
            metric_version,
            &self.run_id,
            population,
            unit,
            self.cutoff_unix_ms,
        );
        result.source_ids = self
            .evidence
            .iter()
            .filter(|(_, record)| {
                record
                    .content
                    .get("population")
                    .and_then(|value| value.as_str())
                    .unwrap_or("actual")
                    == population
            })
            .map(|(source, _)| source.clone())
            .collect();
        result.limitations = self
            .missing_references
            .iter()
            .map(|gap| gap.reason.clone())
            .collect();
        result.limitations.sort();
        result.limitations.dedup();
        result
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MetricCoverage {
    pub decidable: u64,
    pub expected: Option<u64>,
}

impl MetricCoverage {
    pub fn decidable(&self) -> u64 {
        self.decidable
    }
    pub fn expected(&self) -> Option<u64> {
        self.expected
    }
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub struct MetricResult {
    pub metric_version: String,
    pub scope: String,
    pub population: String,
    pub state: MetricState,
    pub numerator: Option<u64>,
    pub denominator: Option<u64>,
    pub value: Option<f64>,
    pub lower_bound: Option<f64>,
    pub upper_bound: Option<f64>,
    pub decimal_total: Option<Decimal>,
    pub decimal_lower_bound: Option<Decimal>,
    pub unit: String,
    pub cutoff_unix_ms: u64,
    pub source_ids: Vec<ScopedEvidence>,
    pub missing_count: u64,
    pub coverage: MetricCoverage,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunAggregate {
    pub combined: Option<MetricResult>,
    pub separate: Vec<MetricResult>,
}

impl RunAggregate {
    pub fn combined(&self) -> Option<&MetricResult> {
        self.combined.as_ref()
    }
    pub fn separate(&self) -> &[MetricResult] {
        &self.separate
    }
}

impl MetricResult {
    pub fn new(
        metric_version: impl Into<String>,
        scope: impl Into<String>,
        population: impl Into<String>,
        unit: impl Into<String>,
        cutoff_unix_ms: u64,
    ) -> Self {
        Self {
            metric_version: metric_version.into(),
            scope: scope.into(),
            population: population.into(),
            state: MetricState::Unavailable,
            numerator: None,
            denominator: None,
            value: None,
            lower_bound: None,
            upper_bound: None,
            decimal_total: None,
            decimal_lower_bound: None,
            unit: unit.into(),
            cutoff_unix_ms,
            source_ids: Vec::new(),
            missing_count: 0,
            coverage: MetricCoverage {
                decidable: 0,
                expected: None,
            },
            limitations: Vec::new(),
        }
    }

    pub fn state(&self) -> MetricState {
        self.state
    }
    pub fn metric_version(&self) -> &str {
        &self.metric_version
    }
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn population(&self) -> &str {
        &self.population
    }
    pub fn unit(&self) -> &str {
        &self.unit
    }
    pub fn cutoff_unix_ms(&self) -> u64 {
        self.cutoff_unix_ms
    }
    pub fn numerator(&self) -> Option<u64> {
        self.numerator
    }
    pub fn denominator(&self) -> Option<u64> {
        self.denominator
    }
    pub fn value(&self) -> Option<f64> {
        self.value
    }
    pub fn bounds(&self) -> (Option<f64>, Option<f64>) {
        (self.lower_bound, self.upper_bound)
    }
    pub fn coverage(&self) -> &MetricCoverage {
        &self.coverage
    }
    pub fn decimal_total(&self) -> Option<Decimal> {
        self.decimal_total
    }
    pub fn decimal_lower_bound(&self) -> Option<Decimal> {
        self.decimal_lower_bound
    }
    pub fn missing_count(&self) -> u64 {
        self.missing_count
    }
    pub fn sources(&self) -> &[ScopedEvidence] {
        &self.source_ids
    }
    pub fn limitations(&self) -> &[String] {
        &self.limitations
    }

    pub fn mark_observed_subset(&mut self, reason: impl Into<String>) {
        self.add_limitation(reason.into());
        if self.state != MetricState::IntegrityFailure {
            self.state = MetricState::ObservedSubset;
            self.denominator = None;
            self.coverage.expected = None;
        }
        self.clear_comparable_values();
    }

    pub fn mark_integrity_failure(&mut self, reason: impl Into<String>) {
        self.add_limitation(reason.into());
        self.state = MetricState::IntegrityFailure;
        self.clear_comparable_values();
        self.decimal_lower_bound = None;
    }

    pub(super) fn add_limitation(&mut self, reason: String) {
        if !self.limitations.contains(&reason) {
            self.limitations.push(reason);
        }
    }

    fn clear_comparable_values(&mut self) {
        self.value = None;
        self.lower_bound = None;
        self.upper_bound = None;
    }

    pub fn set_observed_total(&mut self, total: Decimal, missing: u64, additive: bool) {
        self.decimal_total = Some(total);
        self.missing_count = self.missing_count.max(missing);
        self.numerator = None;
        self.mark_observed_subset("incomplete-total-coverage");
        self.decimal_lower_bound =
            (additive && total >= Decimal::ZERO && self.state != MetricState::IntegrityFailure)
                .then_some(total);
    }

    pub fn set_ratio(&mut self, numerator: u64, denominator: Option<u64>, missing: u64) {
        let prior_state = self.state;
        let prior_unknown = prior_state == MetricState::Unavailable
            && self.numerator.is_some()
            && self.denominator.is_none();
        let prior_coverage = self.coverage.clone();
        let missing = missing.max(self.missing_count);
        self.numerator = Some(numerator);
        self.denominator = denominator;
        self.missing_count = missing;
        self.coverage = MetricCoverage {
            decidable: denominator.map_or(numerator, |d| d.saturating_sub(missing)),
            expected: denominator,
        };
        self.value = None;
        self.lower_bound = None;
        self.upper_bound = None;
        self.state = match denominator {
            None => MetricState::Unavailable,
            Some(0) if missing == 0 && numerator == 0 => MetricState::NotApplicable,
            Some(d) if numerator > d || missing > d.saturating_sub(numerator) => {
                MetricState::IntegrityFailure
            }
            Some(d) if missing > 0 => {
                self.lower_bound = Some(numerator as f64 / d as f64);
                self.upper_bound = Some((numerator + missing) as f64 / d as f64);
                MetricState::Interval
            }
            Some(d) => {
                self.value = Some(numerator as f64 / d as f64);
                MetricState::Complete
            }
        };
        if prior_state == MetricState::IntegrityFailure
            || self.state == MetricState::IntegrityFailure
        {
            self.mark_integrity_failure("invalid-or-conflicting-evidence");
        } else if prior_state == MetricState::ObservedSubset {
            self.mark_observed_subset("incomplete-population-coverage");
        } else if prior_unknown {
            self.state = MetricState::Unavailable;
            self.denominator = None;
            self.coverage = prior_coverage;
            self.clear_comparable_values();
        }
        if self.state == MetricState::NotApplicable {
            self.add_limitation("zero-denominator".into());
        }
    }
}

pub fn aggregate_runs(results: &[MetricResult]) -> RunAggregate {
    use std::collections::BTreeSet;
    let mut seen = BTreeSet::new();
    let mut combined: Option<MetricResult> = None;
    let mut separate = Vec::new();
    let mut integrity_inputs = Vec::new();
    let mut ordered: Vec<_> = results.iter().collect();
    ordered.sort_by(|a, b| {
        (
            &a.population,
            &a.metric_version,
            &a.unit,
            &a.scope,
            std::cmp::Reverse(a.cutoff_unix_ms),
        )
            .cmp(&(
                &b.population,
                &b.metric_version,
                &b.unit,
                &b.scope,
                std::cmp::Reverse(b.cutoff_unix_ms),
            ))
            .then_with(|| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    });
    for result in ordered {
        let compatible = combined.as_ref().is_none_or(|c| {
            c.metric_version == result.metric_version
                && c.unit == result.unit
                && c.population == result.population
        });
        let pair = match (result.numerator, result.denominator) {
            (Some(n), Some(d)) if d > 0 && n <= d && result.missing_count == 0 => Some((n, d)),
            _ => None,
        };
        let first_revision = seen.insert((
            result.scope.clone(),
            result.population.clone(),
            result.metric_version.clone(),
            result.unit.clone(),
        ));
        let conflicting_revision = first_revision
            && results.iter().any(|other| {
                other.scope == result.scope
                    && other.population == result.population
                    && other.metric_version == result.metric_version
                    && other.unit == result.unit
                    && other.cutoff_unix_ms == result.cutoff_unix_ms
                    && other != result
            });
        if first_revision
            && (result.state == MetricState::IntegrityFailure
                || conflicting_revision
                || (result.state == MetricState::Complete && pair.is_none()))
        {
            let mut failure = result.clone();
            failure.mark_integrity_failure("invalid-or-conflicting-evidence");
            if conflicting_revision {
                failure
                    .limitations
                    .push("conflicting results at the same run cutoff".into());
            }
            integrity_inputs.push(failure.clone());
            separate.push(failure);
            continue;
        }
        if result.state != MetricState::Complete || pair.is_none() || !compatible || !first_revision
        {
            separate.push(result.clone());
            continue;
        }
        let Some((n, d)) = pair else { continue };
        match &mut combined {
            None => {
                let mut first = result.clone();
                first.set_ratio(n, Some(d), 0);
                combined = Some(first);
            }
            Some(total) => {
                let sums =
                    total
                        .numerator
                        .zip(total.denominator)
                        .and_then(|(numerator, denominator)| {
                            numerator.checked_add(n).zip(denominator.checked_add(d))
                        });
                if let Some((numerator, denominator)) = sums {
                    total.set_ratio(numerator, Some(denominator), 0);
                    total.scope = "aggregate".into();
                    total.cutoff_unix_ms = total.cutoff_unix_ms.max(result.cutoff_unix_ms);
                    total.source_ids.extend(result.source_ids.iter().cloned());
                    total.limitations.extend(result.limitations.iter().cloned());
                } else {
                    separate.push(result.clone());
                }
            }
        }
    }
    if let Some(total) = &mut combined {
        if integrity_inputs.iter().any(|result| {
            result.state == MetricState::IntegrityFailure
                && result.population == total.population
                && result.metric_version == total.metric_version
                && result.unit == total.unit
        }) {
            total.mark_integrity_failure("integrity-failure in aggregate inputs");
        }
        total
            .source_ids
            .sort_by(|a, b| (&a.scope, &a.event_id).cmp(&(&b.scope, &b.event_id)));
        total.source_ids.dedup();
        total.limitations.sort();
        total.limitations.dedup();
    }
    RunAggregate { combined, separate }
}
