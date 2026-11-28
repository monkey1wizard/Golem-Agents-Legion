use super::{EvidenceMembership, EvidenceRecord, FreezeError, FrozenInputs, ScopedEvidence};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionScope {
    Run,
    Project,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CorrectionCandidate {
    pub reference: String,
    pub incident: Option<IncidentReference>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CriterionPassRateDelta {
    pub pre: MetricResult,
    pub post: MetricResult,
    pub result: MetricResult,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CorrectionAssessment {
    pub correction_id: String,
    pub revision: u64,
    pub sources: Vec<ScopedEvidence>,
    pub canonical_incident_ids: Vec<IncidentReference>,
    pub confirmed: Vec<IncidentReference>,
    pub candidates: Vec<CorrectionCandidate>,
    pub confirmed_count: u64,
    pub candidate_count: u64,
    pub threshold_met: bool,
    pub recurrence: MetricResult,
    pub criterion_delta: CriterionPassRateDelta,
}

impl CorrectionAssessment {
    pub fn recurrence_description(&self) -> &'static str {
        if self.confirmed_count == 0 && self.candidate_count == 0 {
            if self.recurrence.state == MetricState::Complete {
                "Recurrence not yet observed."
            } else {
                "Recurrence evidence is incomplete."
            }
        } else if self.confirmed_count == 0 {
            "Recurrence candidates remain unconfirmed."
        } else {
            "Post-fix recurrence observed."
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CorrectionEffectiveness {
    pub scope: CorrectionScope,
    pub mechanism_verification: MetricResult,
    pub corrections: Vec<CorrectionAssessment>,
    pub catalog: IncidentCatalog,
}

fn correction_time(value: &serde_json::Value) -> Option<u64> {
    if let Some(time) = value.as_u64() {
        return Some(time);
    }
    let text = value.as_str()?;
    if !text.is_ascii() || text.len() < 20 {
        return None;
    }
    let number = |start, end| {
        let digits = text.get(start..end)?;
        digits
            .bytes()
            .all(|digit| digit.is_ascii_digit())
            .then_some(())?;
        digits.parse::<i64>().ok()
    };
    if &text[4..5] != "-"
        || &text[7..8] != "-"
        || !text[10..11].eq_ignore_ascii_case("t")
        || &text[13..14] != ":"
        || &text[16..17] != ":"
    {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if year < 1970 || !(1..=days_in_month).contains(&day) || hour > 23 || minute > 59 || second > 59
    {
        return None;
    }
    let tail = &text[19..];
    let (fraction, zone) = if let Some(fraction) = tail.strip_prefix('.') {
        let end = fraction.find(|c: char| !c.is_ascii_digit())?;
        if !(1..=9).contains(&end) {
            return None;
        }
        let digits = format!("{:0<3}", &fraction[..end]);
        let millis = digits[..3].parse::<i64>().ok()?
            + i64::from(digits[3..].bytes().any(|digit| digit != b'0'));
        (millis, &fraction[end..])
    } else {
        (0, tail)
    };
    let offset = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        if zone.len() != 6 || !matches!(&zone[..1], "+" | "-") || &zone[3..4] != ":" {
            return None;
        }
        if !zone[1..3]
            .bytes()
            .chain(zone[4..6].bytes())
            .all(|digit| digit.is_ascii_digit())
        {
            return None;
        }
        let hours = zone[1..3].parse::<i64>().ok()?;
        let minutes = zone[4..6].parse::<i64>().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        (hours * 3600 + minutes * 60) * if zone.starts_with('-') { -1 } else { 1 }
    };
    let year = year - i64::from(month <= 2);
    let era = year / 400;
    let era_year = year - era * 400;
    let march_month = month + if month > 2 { -3 } else { 9 };
    let days = era * 146097 + era_year * 365 + era_year / 4 - era_year / 100
        + (153 * march_month + 2) / 5
        + day
        - 1
        - 719468;
    u64::try_from((days * 86400 + hour * 3600 + minute * 60 + second - offset) * 1000 + fraction)
        .ok()
}

fn correction_rule_matches(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    let version = &left["version"];
    left["rule_id"]
        .as_str()
        .is_some_and(|id| !id.trim().is_empty())
        && left["rule_id"] == right["rule_id"]
        && (version.as_u64().is_some_and(|n| n > 0)
            || version.as_str().is_some_and(|v| !v.trim().is_empty()))
        && version == &right["version"]
        && correction_time(&left["effective_at"])
            .is_some_and(|time| Some(time) == correction_time(&right["effective_at"]))
}

fn correction_reference_verified(input: &MetricInput, reference: &serde_json::Value) -> bool {
    let Some(id) = reference["evidence_id"].as_str() else {
        return false;
    };
    let Some(digest) = reference["sha256"].as_str() else {
        return false;
    };
    let matches: BTreeSet<_> = input
        .evidence
        .iter()
        .filter(|(s, r)| {
            r.event_id == id
                && r.recorded_at_unix_ms <= input.cutoff_unix_ms
                && reference["scope"]
                    .as_str()
                    .is_none_or(|scope| scope == s.scope)
        })
        .map(|(s, _)| (&s.scope, &s.event_id, &s.digest))
        .collect();
    matches.len() == 1 && matches.iter().all(|(_, _, saved)| saved.as_str() == digest)
}

fn correction_rule_verified(input: &MetricInput, record: &EvidenceRecord) -> bool {
    record.content["rule"]["evidence_refs"]
        .as_array()
        .is_some_and(|refs| {
            !refs.is_empty()
                && refs.iter().all(|reference| {
                    correction_reference_verified(input, reference)
                        && !input.missing_references.iter().any(|gap| {
                            gap.source_id == record.event_id
                                && gap.source_scope == record.run_id
                                && reference["evidence_id"] == gap.reference
                        })
                })
        })
}

fn correction_resolve(catalog: &IncidentCatalog, id: &str) -> Option<IncidentReference> {
    let references: BTreeSet<_> = catalog
        .aliases()
        .iter()
        .filter(|((_, alias), _)| alias == id)
        .flat_map(|(_, references)| references.iter().cloned())
        .collect();
    if references.len() == 1 {
        references.into_iter().next()
    } else {
        None
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct RecurrenceProof<'a> {
    checker: &'a str,
    trigger: &'a str,
    occurred_at: u64,
    applied_at: u64,
    outcome: &'a str,
}

fn recurrence_proofs<'a>(
    input: &'a MetricInput,
    catalog: &IncidentCatalog,
    correction: &EvidenceRecord,
) -> BTreeMap<IncidentReference, BTreeSet<RecurrenceProof<'a>>> {
    let content = &correction.content;
    if content["population"] != "control"
        || content["mechanism"].is_null()
        || !correction_rule_verified(input, correction)
    {
        return BTreeMap::new();
    }
    let mechanism_sha256 = crate::usage::digest_bytes(content["mechanism"].to_string().as_bytes());
    let mut proofs = BTreeMap::<_, BTreeSet<_>>::new();
    for (source, record) in &input.evidence {
        let proof = &record.content;
        if record.source_kind != "recurrence-proof"
            || record.source_version != "1"
            || proof["population"] != "control"
            || !correction_rule_matches(&content["rule"], &proof["rule"])
            || proof["correction_id"] != content["correction_id"]
            || proof["correction_revision"] != content["revision"]
            || proof["mechanism_sha256"] != mechanism_sha256
            || input
                .missing_references
                .iter()
                .any(|gap| gap.source_scope == source.scope && gap.source_id == source.event_id)
        {
            continue;
        }
        let Some((identity, proof)) = recurrence_proof(input, catalog, record) else {
            continue;
        };
        proofs.entry(identity.clone()).or_default().insert(proof);
    }
    proofs
}

fn recurrence_proof<'a, 'b>(
    input: &MetricInput,
    catalog: &'b IncidentCatalog,
    record: &'a EvidenceRecord,
) -> Option<(&'b IncidentReference, RecurrenceProof<'a>)> {
    let proof = &record.content;
    let checker = proof["checker_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    let trigger = proof["trigger_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    let outcome = proof["outcome"].as_str()?;
    let occurred_at = correction_time(&proof["occurred_at"])?;
    let applied_at = correction_time(&proof["applied_at"])?;
    let activated_at = correction_time(&proof["rule"]["effective_at"])?;
    if activated_at >= occurred_at || occurred_at.max(applied_at) > record.recorded_at_unix_ms {
        return None;
    }
    let [reference] = proof["evidence_refs"].as_array()?.as_slice() else {
        return None;
    };
    let scope = reference["scope"].as_str()?;
    let id = reference["event_id"].as_str()?;
    let digest = reference["sha256"].as_str()?;
    let (source, original) = input.evidence.iter().find(|(s, r)| {
        s.scope == scope
            && s.event_id == id
            && s.digest == digest
            && r.run_id == scope
            && r.event_id == id
            && r.content["population"] == "control"
            && r.recorded_at_unix_ms == occurred_at
    })?;
    let identity = catalog.resolve(scope, id)?;
    let incident = catalog.incidents.iter().find(|i| i.identity == *identity)?;
    let root = if incident.attempt_ids.is_empty() {
        matches!(
            original.source_kind.as_str(),
            "operation" | "operation-end" | "operation-terminal" | "operation-interrupted"
        )
    } else {
        matches!(
            original.source_kind.as_str(),
            "attempt" | "phase" | "workdir-observation"
        ) && original.attempt_id.as_deref() == Some(identity.incident_id())
    };
    (root
        && original.operation_id == identity.operation_id
        && incident.sources.contains(source)
        && incident.first_failure_unix_ms == Some(occurred_at))
    .then_some((
        identity,
        RecurrenceProof {
            checker,
            trigger,
            occurred_at,
            applied_at,
            outcome,
        },
    ))
}

fn independent_recurrence_incident(incident: &FailureIncident) -> bool {
    !incident.ancestry_unresolved
        && incident.previous_incident.is_none()
        && incident.first_failure_unix_ms.is_some()
        && !incident
            .limitations
            .iter()
            .any(|reason| reason == "task-identity-unknown")
}

fn correction_criterion_delta(
    input: &MetricInput,
    population: &str,
    effective_at: Option<u64>,
) -> Result<CriterionPassRateDelta, FreezeError> {
    let mut post_input = input.clone();
    post_input
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    let mut pre_input = post_input.clone();
    pre_input
        .evidence
        .retain(|(_, r)| effective_at.is_some_and(|time| r.recorded_at_unix_ms < time));
    pre_input.cutoff_unix_ms = effective_at
        .unwrap_or(0)
        .saturating_sub(1)
        .min(input.cutoff_unix_ms);
    let pre = correctness(&pre_input, population)?.current_pass;
    let post = correctness(&post_input, population)?.current_pass;
    let mut result = input.metric_result(
        "correction-criterion-delta-v1",
        population,
        "percentage-points",
    );
    if effective_at.is_none_or(|time| time > input.cutoff_unix_ms) {
        result.add_limitation("effective-time-unavailable-at-cutoff".into());
    } else if pre_input.criterion_membership(population)?
        != post_input.criterion_membership(population)?
    {
        result.add_limitation("not-comparable".into());
    } else if let (
        MetricState::Complete,
        MetricState::Complete,
        Some(pre_value),
        Some(post_value),
    ) = (pre.state, post.state, pre.value, post.value)
    {
        result.state = MetricState::Complete;
        result.value = Some((post_value - pre_value) * 100.0);
        result.coverage = post.coverage.clone();
    } else {
        result.missing_count = pre.missing_count + post.missing_count;
        result.add_limitation("criterion-pass-rates-unavailable".into());
    }
    Ok(CriterionPassRateDelta { pre, post, result })
}

pub fn correction_effectiveness(
    input: &MetricInput,
    population: &str,
    scope: CorrectionScope,
) -> Result<CorrectionEffectiveness, FreezeError> {
    let mut ordered = input.clone();
    ordered.missing_references.retain(|gap| {
        !input.evidence.iter().any(|(source, record)| {
            source.scope == gap.source_scope
                && source.event_id == gap.source_id
                && incident_population(record) != population
        })
    });
    ordered
        .evidence
        .retain(|(_, record)| record.recorded_at_unix_ms <= input.cutoff_unix_ms);
    ordered.evidence.sort_by(|a, b| a.0.cmp(&b.0));
    let input = &ordered;
    let catalog = incident_catalog(input, population)?;
    let project_unknown = if scope == CorrectionScope::Project {
        catalog
            .attempts
            .iter()
            .filter(|attempt| {
                attempt.membership == EvidenceMembership::Context
                    && attempt.outcome == AttemptOutcome::Unknown
            })
            .count() as u64
    } else {
        0
    };
    let mut saved: BTreeMap<(String, u64), (&ScopedEvidence, &EvidenceRecord)> = BTreeMap::new();
    for (source, record) in &input.evidence {
        if record.source_kind != "correction"
            || incident_population(record) != population
            || record.recorded_at_unix_ms > input.cutoff_unix_ms
        {
            continue;
        }
        let id = record.content["correction_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| FreezeError::Integrity(record.event_id.clone()))?;
        let revision = record.content["revision"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| FreezeError::Integrity(record.event_id.clone()))?;
        if let Some((_, prior)) = saved.insert((id.into(), revision), (source, record)) {
            if !super::store::same_content(prior, record) {
                return Err(FreezeError::Integrity(format!(
                    "conflicting correction:{id}:{revision}"
                )));
            }
        }
    }
    let mut latest = BTreeMap::new();
    for ((id, revision), record) in &saved {
        latest.insert(id.clone(), (*revision, *record));
    }
    let mut mechanism_verification =
        input.metric_result("correction-mechanism-verification-v1", population, "ratio");
    let mut mechanisms = 0;
    let mut verified = 0;
    let mut unknown = 0;
    let mut corrections = Vec::new();
    for (id, (revision, (_, record))) in latest {
        if !record.content["mechanism"].is_null() {
            mechanisms += 1;
            match record.content["verification"]["status"].as_str() {
                Some("pass") => verified += 1,
                Some("fail") => {}
                _ => unknown += 1,
            }
        }
        let rule = &record.content["rule"];
        let rule_id = rule["rule_id"].as_str().filter(|id| !id.trim().is_empty());
        let effective_at = correction_time(&rule["effective_at"]);
        let mut claims: BTreeMap<IncidentReference, bool> = BTreeMap::new();
        let mut unresolved = BTreeMap::new();
        for (_, claim) in saved.values() {
            if claim.content["rule"]["rule_id"] != rule["rule_id"]
                || (rule_id.is_none() && claim.content["correction_id"] != id)
            {
                continue;
            }
            let claimed_rule = &claim.content["rule"];
            if (!claimed_rule["version"].is_null()
                && !rule["version"].is_null()
                && claimed_rule["version"] != rule["version"])
                || correction_time(&claimed_rule["effective_at"])
                    .zip(effective_at)
                    .is_some_and(|(left, right)| left != right)
            {
                continue;
            }
            let matching = correction_rule_matches(rule, &claim.content["rule"])
                && correction_rule_verified(input, claim);
            for reference in claim.content["incident_ids"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let Some(reference) = reference.as_str() else {
                    continue;
                };
                if let Some(incident) = correction_resolve(&catalog, reference) {
                    claims
                        .entry(incident)
                        .and_modify(|known| *known |= matching)
                        .or_insert(matching);
                } else {
                    unresolved
                        .entry(reference.to_owned())
                        .or_insert(CorrectionCandidate {
                            reference: reference.into(),
                            incident: None,
                            reasons: vec!["incident-identity-unresolved-or-ambiguous".into()],
                        });
                }
            }
        }
        for incident in catalog.incidents() {
            let named = rule_id.is_some_and(|rule_id| {
                incident.sources().iter().any(|source| {
                    input.evidence.iter().any(|(s, r)| {
                        s == source
                            && (incident_evidence_value(r, "rule_id") == rule_id
                                || r.content["evidence_refs"].as_array().is_some_and(|refs| {
                                    refs.iter().any(|r| r["rule_id"] == rule_id)
                                }))
                    })
                })
            });
            if named {
                claims.entry(incident.identity.clone()).or_insert(false);
            }
        }
        let proofs = recurrence_proofs(input, &catalog, record);
        for identity in proofs.keys() {
            claims.insert(identity.clone(), true);
        }
        let mut triggers = BTreeMap::<_, BTreeSet<_>>::new();
        for (identity, evaluated) in &proofs {
            for proof in evaluated {
                triggers
                    .entry((proof.checker, proof.trigger))
                    .or_default()
                    .insert(identity);
            }
        }
        let verified: BTreeMap<_, _> = catalog
            .incidents
            .iter()
            .filter_map(|incident| {
                let evaluated = proofs.get(&incident.identity)?;
                let proof = evaluated.first().filter(|proof| {
                    evaluated.len() == 1
                        && proof.outcome == "violation"
                        && independent_recurrence_incident(incident)
                        && triggers[&(proof.checker, proof.trigger)].len() == 1
                })?;
                Some((&incident.identity, proof))
            })
            .collect();
        let application_times: BTreeSet<_> =
            verified.values().map(|proof| proof.applied_at).collect();
        let applied_at = application_times
            .first()
            .copied()
            .filter(|_| application_times.len() == 1);
        let mut confirmed = Vec::new();
        let mut candidates: Vec<_> = unresolved.into_values().collect();
        for (identity, matching) in &claims {
            let incident = catalog
                .incidents
                .iter()
                .find(|i| &i.identity == identity)
                .ok_or_else(|| {
                    FreezeError::Integrity("resolved incident absent from catalog".into())
                })?;
            if scope == CorrectionScope::Run && incident.membership == EvidenceMembership::Context {
                continue;
            }
            if incident
                .first_failure_unix_ms
                .zip(effective_at)
                .is_some_and(|(time, effective)| time < effective)
                || incident
                    .first_failure_unix_ms
                    .zip(applied_at)
                    .is_some_and(|(time, applied)| time < applied)
            {
                continue;
            }
            let mut reasons = Vec::new();
            if !matching || !correction_rule_matches(rule, rule) {
                reasons.push("effective-rule-or-provenance-unconfirmed".into());
            }
            if incident.first_failure_unix_ms.is_none() {
                reasons.push("failure-time-unknown".into());
            }
            let proof = verified.get(identity);
            let violation_verified = proofs.get(identity).is_some_and(|evaluated| {
                evaluated.len() == 1
                    && evaluated
                        .first()
                        .is_some_and(|proof| proof.outcome == "violation")
            });
            if !violation_verified {
                reasons.push("incident-violation-proof-unverified".into());
            }
            if proof.is_none() {
                reasons.push("incident-independence-unconfirmed".into());
            }
            if applied_at.is_none() {
                reasons.push("correction-application-unverified".into());
            }
            let corroborated = proof.zip(applied_at).is_some_and(|(proof, applied)| {
                proof.occurred_at > applied
                    && verified
                        .values()
                        .any(|prior| prior.checker == proof.checker && prior.occurred_at < applied)
            });
            if !corroborated {
                reasons.push("two-independent-incident-threshold-unconfirmed".into());
            }
            if reasons.is_empty() {
                confirmed.push(identity.clone());
            } else {
                candidates.push(CorrectionCandidate {
                    reference: identity.incident_id.clone(),
                    incident: Some(identity.clone()),
                    reasons,
                });
            }
        }
        let confirmed_count = confirmed.len() as u64;
        let candidate_count = candidates.len() as u64;
        let mut recurrence =
            input.metric_result("correction-recurrence-v1", population, "incidents");
        if scope == CorrectionScope::Project {
            recurrence.scope = "project".into();
        }
        recurrence.state = MetricState::Complete;
        recurrence.numerator = Some(confirmed_count);
        recurrence.missing_count = candidate_count + catalog.result.missing_count + project_unknown;
        recurrence.coverage.decidable = confirmed_count;
        recurrence.add_limitation("rule-opportunity-denominator-unavailable".into());
        for gap in &input.missing_references {
            recurrence.add_limitation(
                serde_json::json!({
                    "source_scope":gap.source_scope, "source_id":gap.source_id,
                    "reference":gap.reference, "reason":gap.reason, "remedy":gap.remedy,
                })
                .to_string(),
            );
        }
        if candidate_count > 0
            || project_unknown > 0
            || catalog.result.state == MetricState::ObservedSubset
        {
            recurrence.mark_observed_subset("recurrence-evidence-incomplete");
        }
        for candidate in &candidates {
            recurrence.add_limitation(format!(
                "candidate:{}:{}",
                candidate.reference,
                candidate.reasons.join(",")
            ));
        }
        corrections.push(CorrectionAssessment {
            sources: input
                .evidence
                .iter()
                .filter(|(_, r)| {
                    r.source_kind == "correction"
                        && r.content["correction_id"] == id
                        && r.content["revision"] == revision
                        && incident_population(r) == population
                })
                .map(|(s, _)| s.clone())
                .collect(),
            correction_id: id,
            revision,
            canonical_incident_ids: claims.keys().cloned().collect(),
            confirmed,
            candidates,
            confirmed_count,
            candidate_count,
            threshold_met: confirmed_count > 0,
            recurrence,
            criterion_delta: correction_criterion_delta(input, population, effective_at)?,
        });
    }
    mechanism_verification.set_ratio(verified, Some(mechanisms), unknown);
    if scope == CorrectionScope::Project {
        mechanism_verification.scope = "project".into();
    }
    Ok(CorrectionEffectiveness {
        scope,
        mechanism_verification,
        corrections,
        catalog,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct CostMeasure {
    pub total: MetricResult,
    pub per_task: MetricResult,
    pub failure: MetricResult,
    pub retry: MetricResult,
    pub failure_share: MetricResult,
    pub retry_share: MetricResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoneyBasis {
    Provider,
    RateEstimate,
    RecordedEstimate,
    ConfirmedCharge,
    Credit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MoneyEfficiency {
    pub basis: MoneyBasis,
    pub unit: Option<dispatch::usage::MoneyUnit>,
    pub kind: Option<dispatch::usage::MoneyKind>,
    pub costs: CostMeasure,
}

#[derive(Debug, Clone, Default)]
pub struct CostAccountingInputs<'a> {
    pub snapshot: Option<&'a crate::usage::UsageSnapshot>,
    pub rates: Option<&'a crate::usage::pricing::RateSet>,
    pub pricing_inputs: &'a [crate::usage::pricing::PricingInput],
    pub assessment: Option<&'a crate::usage::assessment::AssessmentRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CostEfficiency {
    pub result: MetricResult,
    pub accepted_tasks: MetricResult,
    pub tokens: CostMeasure,
    pub token_categories: Vec<(dispatch::usage::UsageCategory, CostMeasure)>,
    pub money: Vec<MoneyEfficiency>,
    pub cache_share: MetricResult,
    pub reasoning_share: MetricResult,
    pub capture_coverage: MetricResult,
    pub token_coverage: MetricResult,
    pub model_coverage: MetricResult,
    pub cost_coverage: MetricResult,
    pub elapsed_ms: MetricResult,
    pub elapsed_per_task_ms: MetricResult,
    pub active_ms: CostMeasure,
    pub role_ms: CostMeasure,
    pub role_times_ms: BTreeMap<String, MetricResult>,
    pub phase_times_ms: BTreeMap<String, MetricResult>,
    pub operation_active_ms: MetricResult,
    pub operation_phase_ms: BTreeMap<String, MetricResult>,
    pub throughput_per_hour: MetricResult,
    pub intervention: MetricResult,
    pub owner_wait_ms: Option<u64>,
    pub unrecovered_waiting_ms: Option<u64>,
    pub rate_set_digest: Option<String>,
    pub assessment: Option<crate::usage::assessment::Assessment>,
    pub reconciliation: crate::usage::Reconciliation,
}

pub fn cost_efficiency(
    input: &MetricInput,
    population: &str,
) -> Result<CostEfficiency, FreezeError> {
    cost_efficiency_with_inputs(input, population, &CostAccountingInputs::default())
}

#[derive(Default)]
struct CostAmounts {
    total: Option<Decimal>,
    failure: Decimal,
    retry: Decimal,
    complete: bool,
    classified: bool,
    retry_known: bool,
    unknown_failure: Decimal,
}

impl CostAmounts {
    fn add(
        &mut self,
        amount: Decimal,
        outcome: AttemptOutcome,
        retry: Option<bool>,
    ) -> Result<(), FreezeError> {
        self.total = Some(cost_add(self.total.unwrap_or_default(), amount)?);
        if outcome == AttemptOutcome::Failed {
            self.failure = cost_add(self.failure, amount)?;
        }
        if retry == Some(true) {
            self.retry = cost_add(self.retry, amount)?;
        }
        self.classified &= outcome != AttemptOutcome::Unknown || amount == Decimal::ZERO;
        if outcome == AttemptOutcome::Unknown {
            self.unknown_failure = cost_add(self.unknown_failure, amount)?;
        }
        self.retry_known &= retry.is_some() || amount == Decimal::ZERO;
        Ok(())
    }
}

fn cost_add(left: Decimal, right: Decimal) -> Result<Decimal, FreezeError> {
    left.checked_add(right)
        .ok_or_else(|| FreezeError::Integrity("cost arithmetic overflow".into()))
}

fn cost_total(
    template: &MetricResult,
    amount: Option<Decimal>,
    complete: bool,
    unit: &str,
) -> MetricResult {
    let mut result = template.clone();
    result.unit = unit.into();
    result.numerator = None;
    result.denominator = None;
    result.value = None;
    result.lower_bound = None;
    result.upper_bound = None;
    result.decimal_total = amount;
    result.decimal_lower_bound = None;
    result.state = if amount.is_none() {
        MetricState::Unavailable
    } else if complete {
        MetricState::Complete
    } else {
        MetricState::ObservedSubset
    };
    if !complete && matches!(unit, "tokens" | "milliseconds") {
        result.decimal_lower_bound = amount.filter(|value| *value >= Decimal::ZERO);
    }
    if matches!(unit, "tokens" | "milliseconds") {
        use rust_decimal::prelude::ToPrimitive;
        result.numerator = amount.and_then(|value| value.to_u64());
        if complete {
            result.value = amount.and_then(|value| value.to_f64());
        }
    }
    result
}

fn cost_unit_cost(total: &MetricResult, accepted: &MetricResult) -> MetricResult {
    let mut result = total.clone();
    result.unit = format!("{}/accepted-task", total.unit);
    result.value = None;
    result.decimal_total = None;
    result.decimal_lower_bound = None;
    result.lower_bound = None;
    result.upper_bound = None;
    let count = (accepted.denominator.is_some() && accepted.missing_count == 0)
        .then_some(accepted.numerator)
        .flatten();
    result.denominator = count;
    match count {
        Some(0) => {
            result.state = MetricState::NotApplicable;
            result.add_limitation("zero-accepted-tasks".into());
        }
        Some(count) => {
            result.decimal_total = total
                .decimal_total
                .and_then(|v| v.checked_div(Decimal::from(count)));
            result.decimal_lower_bound = total
                .decimal_lower_bound
                .and_then(|v| v.checked_div(Decimal::from(count)));
            if total.state == MetricState::Complete
                && matches!(total.unit.as_str(), "tokens" | "milliseconds")
            {
                use rust_decimal::prelude::ToPrimitive;
                result.value = result.decimal_total.and_then(|v| v.to_f64());
            }
        }
        None => {
            result.state = MetricState::Unavailable;
            result.add_limitation("accepted-task-count-unknown".into());
        }
    }
    result
}

fn cost_share(
    template: &MetricResult,
    part: Decimal,
    total: Option<Decimal>,
    complete: bool,
) -> MetricResult {
    use rust_decimal::prelude::ToPrimitive;
    let mut result = cost_total(template, Some(part), complete, "ratio");
    result.numerator = part.to_u64().filter(|_| part.fract().is_zero());
    result.denominator = total.and_then(|v| v.to_u64().filter(|_| v.fract().is_zero()));
    result.value = None;
    result.decimal_total = None;
    result.decimal_lower_bound = None;
    if total.is_none() {
        result.state = MetricState::Unavailable;
        result.numerator = None;
    } else if complete {
        match total {
            Some(value) if value == Decimal::ZERO => {
                result.state = MetricState::NotApplicable;
                result.add_limitation("zero-denominator".into());
            }
            Some(value) => {
                result.decimal_total = part.checked_div(value);
                result.value = result.decimal_total.and_then(|v| v.to_f64());
            }
            None => result.state = MetricState::Unavailable,
        }
    } else {
        result.denominator = None;
    }
    result
}

fn cost_measure(
    template: &MetricResult,
    amounts: &CostAmounts,
    accepted: &MetricResult,
    unit: &str,
) -> CostMeasure {
    let retry_complete = amounts.complete
        && amounts.retry_known
        && !template.limitations.iter().any(|reason| {
            reason.starts_with("parent-attempt-unresolved:")
                || reason.starts_with("repair-predecessor-unknown:")
                || reason.starts_with("fix-attempt-ambiguous:")
        });
    let total = cost_total(template, amounts.total, amounts.complete, unit);
    let failure = cost_total(
        template,
        amounts.total.map(|_| amounts.failure),
        amounts.complete && amounts.classified,
        unit,
    );
    let retry = cost_total(
        template,
        amounts.total.map(|_| amounts.retry),
        retry_complete,
        unit,
    );
    let mut failure_share = cost_share(
        template,
        amounts.failure,
        amounts.total,
        amounts.complete && amounts.classified,
    );
    if amounts.complete
        && !amounts.classified
        && amounts.failure >= Decimal::ZERO
        && amounts.unknown_failure > Decimal::ZERO
    {
        use rust_decimal::prelude::ToPrimitive;
        if let Some(total) = amounts.total.filter(|v| *v > Decimal::ZERO) {
            let upper = amounts.failure.checked_add(amounts.unknown_failure);
            if upper.is_some_and(|upper| upper <= total) {
                failure_share.state = MetricState::Interval;
                failure_share.denominator = total.to_u64().filter(|_| total.fract().is_zero());
                failure_share.lower_bound =
                    amounts.failure.checked_div(total).and_then(|v| v.to_f64());
                failure_share.upper_bound = upper
                    .and_then(|v| v.checked_div(total))
                    .and_then(|v| v.to_f64());
                failure_share.missing_count = amounts.unknown_failure.to_u64().unwrap_or(1);
            }
        }
    }
    CostMeasure {
        per_task: cost_unit_cost(&total, accepted),
        failure_share,
        retry_share: cost_share(template, amounts.retry, amounts.total, retry_complete),
        total,
        failure,
        retry,
    }
}

fn cost_token_metric(
    tokens: &dispatch::usage::TokenUsage,
    category: dispatch::usage::UsageCategory,
) -> &dispatch::usage::TokenMetric {
    use dispatch::usage::UsageCategory::*;
    match category {
        Input => &tokens.input,
        Output => &tokens.output,
        CachedInput => &tokens.cached_input,
        CacheWrite => &tokens.cache_write,
        Reasoning => &tokens.reasoning,
        Other => &tokens.other,
    }
}

fn cost_token_metric_mut(
    tokens: &mut dispatch::usage::TokenUsage,
    category: dispatch::usage::UsageCategory,
) -> &mut dispatch::usage::TokenMetric {
    use dispatch::usage::UsageCategory::*;
    match category {
        Input => &mut tokens.input,
        Output => &mut tokens.output,
        CachedInput => &mut tokens.cached_input,
        CacheWrite => &mut tokens.cache_write,
        Reasoning => &mut tokens.reasoning,
        Other => &mut tokens.other,
    }
}

pub fn cost_efficiency_with_inputs(
    input: &MetricInput,
    population: &str,
    accounting: &CostAccountingInputs<'_>,
) -> Result<CostEfficiency, FreezeError> {
    use crate::usage::reconcile::{
        reconcile, Amount, MetricKey, ReconcileInput, Treatment, TOKEN_CATEGORIES,
    };
    use dispatch::usage::{Availability, CounterRelation, MoneyKind, MoneyUnit, UsageCategory};
    let mut scoped = input.clone();
    scoped
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    scoped.evidence.sort_by(|a, b| a.0.cmp(&b.0));
    let selected_ids: BTreeSet<_> = scoped
        .population_records(population)
        .filter(|r| r.source_kind != "workdir-observation")
        .filter_map(|r| r.attempt_id.clone())
        .collect();
    let excluded_ids: BTreeSet<_> = scoped
        .run_records()
        .filter(|r| r.source_kind != "workdir-observation" && incident_population(r) != population)
        .filter_map(|r| r.attempt_id.clone())
        .collect();
    scoped.observations.retain(|o| {
        let identity = &o.observation.identity;
        let windows: Vec<_> = TOKEN_CATEGORIES
            .iter()
            .filter_map(|c| cost_token_metric(&o.observation.tokens, *c).count.window)
            .chain(o.observation.cost.window)
            .collect();
        let after_cutoff = !windows.is_empty()
            && windows
                .iter()
                .all(|w| w.end_unix_ms() > input.cutoff_unix_ms);
        !identity
            .run_id
            .as_deref()
            .is_some_and(|r| r != input.run_id)
            && !after_cutoff
            && (population == "actual"
                && !identity
                    .attempt_id
                    .as_ref()
                    .is_some_and(|id| excluded_ids.contains(id) && !selected_ids.contains(id))
                || identity
                    .attempt_id
                    .as_ref()
                    .is_some_and(|id| selected_ids.contains(id)))
    });
    let accepted = correctness(&scoped, population)?.task_convergence().clone();
    let (catalog, retry_attempts) = derive_incident_catalog(&scoped, population)?;
    let attempts: Vec<_> = catalog
        .attempts()
        .iter()
        .filter(|a| a.membership == EvidenceMembership::Run)
        .collect();
    let mut template = input.metric_result("cost-efficiency-v1", population, "usage");
    template.source_ids.sort();
    template.source_ids.dedup();
    for observation in &input.observations {
        if observation.observation.identity.run_id.as_deref() == Some(&input.run_id)
            && TOKEN_CATEGORIES
                .iter()
                .filter_map(|c| {
                    cost_token_metric(&observation.observation.tokens, *c)
                        .count
                        .window
                })
                .chain(observation.observation.cost.window)
                .any(|w| w.end_unix_ms() > input.cutoff_unix_ms)
        {
            template.add_limitation(format!("post-cutoff-usage:{}", observation.observation_id));
        }
    }
    template
        .limitations
        .extend(catalog.result().limitations.iter().cloned());
    for (source, record) in &input.evidence {
        if record.recorded_at_unix_ms > input.cutoff_unix_ms
            && incident_population(record) == population
        {
            template.add_limitation(format!("post-cutoff:{}:{}", source.scope, source.event_id));
        }
    }
    let records: Vec<_> = scoped.population_records(population).collect();
    let expected: BTreeSet<_> = records
        .iter()
        .filter(|r| r.source_kind == "attempt-expected")
        .filter_map(|r| r.attempt_id.as_deref())
        .collect();
    let mut bad = BTreeSet::new();
    for r in &records {
        if r.source_kind == "capture-gap" {
            template.add_limitation(format!("capture-write-gap:{}", r.event_id));
            bad.insert(r.event_id.clone());
        }
        if r.source_kind == "attempt-usage" && r.content["completeness"] != "complete" {
            bad.insert(r.attempt_id.clone().unwrap_or_else(|| r.event_id.clone()));
            template.add_limitation(format!(
                "usage-parse-incomplete:{}:{}",
                r.event_id, r.content
            ));
        }
    }
    let other_population: BTreeSet<_> = scoped
        .run_records()
        .filter(|r| r.source_kind != "workdir-observation" && incident_population(r) != population)
        .filter_map(|r| r.attempt_id.as_deref())
        .collect();
    let mut observations = BTreeMap::new();
    for record in &scoped.observations {
        let identity = &record.observation.identity;
        if identity
            .run_id
            .as_deref()
            .is_some_and(|r| r != input.run_id)
            || identity.attempt_id.as_deref().is_some_and(|a| {
                other_population.contains(a)
                    && !attempts.iter().any(|candidate| candidate.attempt_id == a)
            })
            || population != "actual"
                && !identity
                    .attempt_id
                    .as_deref()
                    .is_some_and(|a| attempts.iter().any(|candidate| candidate.attempt_id == a))
        {
            continue;
        }
        let windows: Vec<_> = TOKEN_CATEGORIES
            .iter()
            .filter_map(|c| {
                cost_token_metric(&record.observation.tokens, *c)
                    .count
                    .window
            })
            .chain(record.observation.cost.window)
            .collect();
        if windows
            .iter()
            .any(|w| w.end_unix_ms() > input.cutoff_unix_ms)
        {
            template.add_limitation(format!("post-cutoff-usage:{}", record.observation_id));
        }
        if !windows.is_empty()
            && windows
                .iter()
                .all(|w| w.end_unix_ms() > input.cutoff_unix_ms)
        {
            continue;
        }
        if let Some(prior) = observations.insert(record.observation_id.clone(), record.clone()) {
            if prior != *record {
                return Err(FreezeError::Integrity(record.observation_id.clone()));
            }
        }
        if identity.run_id.is_none() {
            bad.insert(record.observation_id.clone());
            template.add_limitation(format!("run-association-unknown:{}", record.observation_id));
        }
    }
    let observations: Vec<_> = observations.into_values().collect();
    for id in &expected {
        let usage: Vec<_> = records
            .iter()
            .filter(|r| r.source_kind == "attempt-usage" && r.attempt_id.as_deref() == Some(*id))
            .collect();
        if usage.is_empty()
            || !observations
                .iter()
                .any(|o| o.observation.identity.attempt_id.as_deref() == Some(*id))
        {
            bad.insert((*id).into());
            template.add_limitation(format!("expected-attempt-usage-missing:{id}"));
        }
    }
    for a in &attempts {
        if !expected.contains(a.attempt_id.as_str()) {
            bad.insert(a.attempt_id.clone());
            template.add_limitation(format!("attempt-expectation-missing:{}", a.attempt_id));
        }
    }
    let capture_complete =
        !expected.is_empty() && bad.is_empty() && input.missing_references.is_empty();
    template.missing_count = bad.len() as u64 + input.missing_references.len() as u64;
    template.coverage = MetricCoverage {
        decidable: expected.iter().filter(|id| !bad.contains(**id)).count() as u64,
        expected: (!expected.is_empty()).then_some(expected.len() as u64),
    };
    if expected.is_empty() {
        template.add_limitation("expected-attempt-population-unknown".into());
    }
    let classify = |id: Option<&str>| {
        let matching: Vec<_> = attempts
            .iter()
            .filter(|a| Some(a.attempt_id.as_str()) == id)
            .collect();
        (
            if let [a] = matching.as_slice() {
                a.outcome
            } else {
                AttemptOutcome::Unknown
            },
            if let [a] = matching.as_slice() {
                Some(retry_attempts.contains(&(
                    a.scope.clone(),
                    a.operation_id.clone(),
                    a.attempt_id.clone(),
                )))
            } else {
                None
            },
        )
    };
    let observation_index: BTreeMap<_, _> = observations
        .iter()
        .map(|o| (o.observation_id.as_str(), o))
        .collect();
    let mut intervals = BTreeMap::new();
    for interval in &input.intervals {
        if !attempts.iter().any(|a| a.attempt_id == interval.attempt_id) {
            if population != "actual"
                || excluded_ids.contains(&interval.attempt_id)
                || catalog.attempts().iter().any(|a| {
                    a.attempt_id == interval.attempt_id
                        && a.membership == EvidenceMembership::Context
                })
            {
                continue;
            }
            template.add_limitation(format!(
                "interval-attribution-unknown:{}",
                interval.attempt_id
            ));
        }
        if let Some(prior) = intervals.insert(interval.attempt_id.clone(), interval.clone()) {
            if prior != *interval {
                return Err(FreezeError::Integrity(interval.attempt_id.clone()));
            }
        }
        if interval.end_unix_ms > input.cutoff_unix_ms {
            template.add_limitation(format!("post-cutoff-interval:{}", interval.attempt_id));
        }
    }
    let intervals: Vec<_> = intervals.into_values().collect();
    let reconciliation = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: observations.clone(),
        intervals: intervals.clone(),
    })
    .map_err(|e| FreezeError::Integrity(e.to_string()))?;
    let mut subset_observations = observations.clone();
    for record in &mut subset_observations {
        for category in TOKEN_CATEGORIES {
            let metric = cost_token_metric_mut(&mut record.observation.tokens, category);
            if matches!(metric.relation, CounterRelation::SubsetOf { .. }) {
                metric.relation = CounterRelation::Exclusive;
            }
        }
    }
    let subsets = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: subset_observations,
        intervals: Vec::new(),
    })
    .map_err(|e| FreezeError::Integrity(e.to_string()))?;
    let rows: BTreeMap<_, _> = reconciliation
        .contributions
        .iter()
        .map(|r| ((r.observation_id.as_str(), format!("{:?}", r.metric)), r))
        .collect();
    let accepted_subset = |row: &crate::usage::reconcile::Contribution| -> bool {
        let MetricKey::Tokens(category) = row.metric else {
            return false;
        };
        let observation = &observation_index[row.observation_id.as_str()].observation;
        let CounterRelation::SubsetOf { category: parent } =
            cost_token_metric(&observation.tokens, category).relation
        else {
            return false;
        };
        rows.get(&(
            row.observation_id.as_str(),
            format!("{:?}", MetricKey::Tokens(parent)),
        ))
        .is_some_and(|p| p.treatment == Treatment::Included)
    };
    let mut token_amounts = CostAmounts {
        complete: capture_complete,
        classified: true,
        retry_known: true,
        ..Default::default()
    };
    let mut categories = Vec::new();
    for category in TOKEN_CATEGORIES {
        let mut amounts = CostAmounts {
            complete: capture_complete,
            classified: true,
            retry_known: true,
            ..Default::default()
        };
        for row in reconciliation
            .contributions
            .iter()
            .filter(|r| r.metric == MetricKey::Tokens(category))
        {
            let (outcome, retry) = classify(
                observation_index[row.observation_id.as_str()]
                    .observation
                    .identity
                    .attempt_id
                    .as_deref(),
            );
            match &row.contributed {
                Some(Amount::Tokens(value)) => {
                    amounts.add(Decimal::from(*value), outcome, retry)?;
                    token_amounts.add(Decimal::from(*value), outcome, retry)?;
                }
                _ if matches!(
                    row.treatment,
                    Treatment::Unknown(_) | Treatment::NonAdditive(_)
                ) =>
                {
                    amounts.complete = false;
                    token_amounts.complete = false;
                    template.add_limitation(format!(
                        "token-coverage:{}:{category:?}:{:?}",
                        row.observation_id, row.treatment
                    ));
                }
                _ => {}
            }
        }
        for row in subsets
            .contributions
            .iter()
            .filter(|r| r.metric == MetricKey::Tokens(category) && accepted_subset(r))
        {
            if let Some(Amount::Tokens(value)) = row.contributed {
                let CounterRelation::SubsetOf { category: parent } = cost_token_metric(
                    &observation_index[row.observation_id.as_str()]
                        .observation
                        .tokens,
                    category,
                )
                .relation
                else {
                    continue;
                };
                let parent_row = rows[&(
                    row.observation_id.as_str(),
                    format!("{:?}", MetricKey::Tokens(parent)),
                )];
                if matches!(parent_row.contributed, Some(Amount::Tokens(total)) if value > total) {
                    return Err(FreezeError::Integrity(format!(
                        "subset exceeds accepted parent:{}:{category:?}",
                        row.observation_id
                    )));
                }
                let (outcome, retry) = classify(
                    observation_index[row.observation_id.as_str()]
                        .observation
                        .identity
                        .attempt_id
                        .as_deref(),
                );
                amounts.add(Decimal::from(value), outcome, retry)?;
            } else if matches!(
                row.treatment,
                Treatment::Unknown(_) | Treatment::NonAdditive(_)
            ) {
                amounts.complete = false;
            }
        }
        categories.push((category, amounts));
    }
    let token_categories = categories
        .iter()
        .map(|(c, a)| (*c, cost_measure(&template, a, &accepted, "tokens")))
        .collect();
    let category_amount = |category| {
        categories
            .iter()
            .find(|(c, _)| *c == category)
            .map(|(_, a)| a)
    };
    let subset_share = |part, parent| {
        let part = category_amount(part);
        let base = reconciliation.run.token(parent);
        let mut denominator = base.total.map(Decimal::from);
        if let Some(part) = part {
            let Some(part_total) = part.total else {
                return cost_total(&template, None, false, "ratio");
            };
            let exclusive = reconciliation
                .run
                .token(if parent == UsageCategory::Input {
                    UsageCategory::CachedInput
                } else {
                    UsageCategory::Reasoning
                })
                .total
                .unwrap_or(0);
            denominator = denominator.and_then(|d| d.checked_add(Decimal::from(exclusive)));
            cost_share(
                &template,
                part_total,
                denominator,
                part.complete && base.complete,
            )
        } else {
            cost_total(&template, None, false, "ratio")
        }
    };
    let cache_share = subset_share(UsageCategory::CachedInput, UsageCategory::Input);
    let reasoning_share = subset_share(UsageCategory::Reasoning, UsageCategory::Output);
    let mut money = Vec::new();
    for row in reconciliation
        .contributions
        .iter()
        .filter(|r| r.metric == MetricKey::Cost)
    {
        if let Treatment::Unknown(reason) | Treatment::NonAdditive(reason) = &row.treatment {
            template.add_limitation(format!("money-coverage:{}:{reason}", row.observation_id));
        }
    }
    for subtotal in &reconciliation.run.cost {
        let Some(amount) = &subtotal.subtotal.total else {
            continue;
        };
        let basis = match (&amount.unit, amount.kind) {
            (MoneyUnit::Credit(_), _) => MoneyBasis::Credit,
            (_, MoneyKind::ProviderReported) => MoneyBasis::Provider,
            (_, MoneyKind::Estimated) => MoneyBasis::RecordedEstimate,
            (_, MoneyKind::ConfirmedCharge) => MoneyBasis::ConfirmedCharge,
        };
        let mut amounts = CostAmounts {
            complete: capture_complete && subtotal.subtotal.complete,
            classified: true,
            retry_known: true,
            ..Default::default()
        };
        for row in &reconciliation.contributions {
            if let Some(Amount::Money(value)) = &row.contributed {
                if value.unit == amount.unit && value.kind == amount.kind {
                    let observation = &observation_index[row.observation_id.as_str()].observation;
                    if value.kind == MoneyKind::ConfirmedCharge
                        && (observation.cost.descendants
                            == dispatch::usage::DescendantScope::Unknown
                            || TOKEN_CATEGORIES.iter().any(|category| {
                                cost_token_metric(&observation.tokens, *category)
                                    .count
                                    .descendants
                                    != observation.cost.descendants
                            }))
                    {
                        amounts.complete = false;
                        template.add_limitation(format!(
                            "confirmed-charge-scope-unavailable:{}",
                            row.observation_id
                        ));
                        continue;
                    }
                    let (outcome, retry) = classify(
                        observation_index[row.observation_id.as_str()]
                            .observation
                            .identity
                            .attempt_id
                            .as_deref(),
                    );
                    amounts.add(value.amount, outcome, retry)?;
                }
            }
        }
        let unit = match &amount.unit {
            MoneyUnit::Currency(c) => c.as_str(),
            MoneyUnit::Credit(c) => c.as_str(),
        };
        money.push(MoneyEfficiency {
            basis,
            unit: Some(amount.unit.clone()),
            kind: Some(amount.kind),
            costs: cost_measure(&template, &amounts, &accepted, unit),
        });
    }
    let mut rate_set_digest = None;
    let assessment = if let Some(snapshot) = accounting.snapshot {
        let expected_snapshot =
            reconciliation.snapshot(&snapshot.snapshot_id, snapshot.rate_set_digest.clone());
        if *snapshot != expected_snapshot {
            return Err(FreezeError::Integrity(
                "cost snapshot does not match frozen reconciliation".into(),
            ));
        }
        rate_set_digest = snapshot.rate_set_digest.clone();
        accounting
            .assessment
            .map(|judgment| {
                crate::usage::assessment::assess(judgment, &reconciliation, snapshot)
                    .map_err(|e| FreezeError::Integrity(e.to_string()))
            })
            .transpose()?
    } else {
        if accounting.assessment.is_some()
            || accounting.rates.is_some()
            || !accounting.pricing_inputs.is_empty()
        {
            return Err(FreezeError::Integrity(
                "saved factual snapshot required for cost accounting".into(),
            ));
        }
        None
    };
    if let (Some(snapshot), Some(rates)) = (accounting.snapshot, accounting.rates) {
        if rate_set_digest
            .as_deref()
            .is_some_and(|digest| digest != rates.digest())
        {
            return Err(FreezeError::Integrity("rate-set digest mismatch".into()));
        }
        rate_set_digest = Some(rates.digest().into());
        crate::usage::pricing::price_snapshot(snapshot, accounting.pricing_inputs, rates)
            .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        let mut projected = accounting.pricing_inputs.to_vec();
        for pricing in &mut projected {
            let Some(original) = observation_index.get(pricing.observation_id.as_str()) else {
                return Err(FreezeError::Integrity(pricing.observation_id.clone()));
            };
            if pricing.observation != original.observation {
                return Err(FreezeError::Integrity(format!(
                    "pricing observation differs:{}",
                    pricing.observation_id
                )));
            }
            for category in TOKEN_CATEGORIES {
                let original_row = rows[&(
                    pricing.observation_id.as_str(),
                    format!("{:?}", MetricKey::Tokens(category)),
                )];
                let subset_row = subsets.contributions.iter().find(|r| {
                    r.observation_id == pricing.observation_id
                        && r.metric == MetricKey::Tokens(category)
                        && accepted_subset(r)
                });
                let amount = original_row
                    .contributed
                    .as_ref()
                    .or_else(|| subset_row.and_then(|r| r.contributed.as_ref()));
                let metric = cost_token_metric_mut(&mut pricing.observation.tokens, category);
                if let Some(Amount::Tokens(value)) = amount {
                    metric.count.value = Availability::Reported {
                        value: dispatch::usage::TokenCount::new(*value)
                            .map_err(|e| FreezeError::Integrity(e.to_string()))?,
                    };
                    metric.count.semantics = dispatch::usage::CounterSemantics::Delta;
                } else if matches!(original_row.treatment, Treatment::Excluded(_)) {
                    metric.count.value = Availability::Reported {
                        value: dispatch::usage::TokenCount::new(0)
                            .map_err(|e| FreezeError::Integrity(e.to_string()))?,
                    };
                    metric.count.semantics = dispatch::usage::CounterSemantics::Delta;
                }
            }
        }
        let projected_priced = crate::usage::pricing::price_snapshot(snapshot, &projected, rates)
            .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        let mut estimates: Vec<(dispatch::usage::MoneyUnit, CostAmounts)> = Vec::new();
        let mut unknown = false;
        for p in &projected_priced.observations {
            if !reconciliation.contributions.iter().any(|r| {
                r.observation_id == p.observation_id
                    && matches!(r.contributed, Some(Amount::Tokens(v)) if v > 0)
            }) {
                continue;
            }
            match &p.rate_estimate {
                crate::usage::pricing::Estimate::Known { amount } => {
                    let index = estimates
                        .iter()
                        .position(|(unit, _)| *unit == amount.unit)
                        .unwrap_or_else(|| {
                            estimates.push((
                                amount.unit.clone(),
                                CostAmounts {
                                    complete: capture_complete && token_amounts.complete,
                                    classified: true,
                                    retry_known: true,
                                    ..Default::default()
                                },
                            ));
                            estimates.len() - 1
                        });
                    let (outcome, retry) = classify(
                        observation_index[p.observation_id.as_str()]
                            .observation
                            .identity
                            .attempt_id
                            .as_deref(),
                    );
                    estimates[index].1.add(amount.amount, outcome, retry)?;
                }
                crate::usage::pricing::Estimate::Unknown { reason } => {
                    unknown = true;
                    template.add_limitation(format!(
                        "rate-estimate-unavailable:{}:{reason}",
                        p.observation_id
                    ));
                }
            }
        }
        for (unit, mut amounts) in estimates {
            amounts.complete &= !unknown;
            let name = match &unit {
                MoneyUnit::Currency(c) => c.as_str(),
                MoneyUnit::Credit(c) => c.as_str(),
            };
            money.push(MoneyEfficiency {
                basis: MoneyBasis::RateEstimate,
                unit: Some(unit.clone()),
                kind: Some(MoneyKind::Estimated),
                costs: cost_measure(&template, &amounts, &accepted, name),
            });
        }
    }
    for basis in [
        MoneyBasis::Provider,
        MoneyBasis::RateEstimate,
        MoneyBasis::ConfirmedCharge,
        MoneyBasis::Credit,
    ] {
        if !money.iter().any(|m| m.basis == basis) {
            let mut missing = template.clone();
            missing.add_limitation(format!("money-source-unavailable:{basis:?}"));
            money.push(MoneyEfficiency {
                basis,
                unit: None,
                kind: None,
                costs: cost_measure(&missing, &CostAmounts::default(), &accepted, "money"),
            });
        }
    }
    let mut time_amounts = CostAmounts {
        complete: capture_complete,
        classified: true,
        retry_known: true,
        ..Default::default()
    };
    let mut role_times: BTreeMap<String, Decimal> = BTreeMap::new();
    let mut phase_times: BTreeMap<String, Decimal> = BTreeMap::new();
    for interval in &intervals {
        if interval.end_unix_ms <= input.cutoff_unix_ms {
            let duration = interval.end_unix_ms - interval.start_unix_ms;
            let matching: Vec<_> = attempts
                .iter()
                .filter(|a| a.attempt_id == interval.attempt_id)
                .collect();
            let (outcome, retry) = classify(Some(&interval.attempt_id));
            time_amounts.add(Decimal::from(duration), outcome, retry)?;
            let phase_name = if let [a] = matching.as_slice() {
                a.phase.as_str()
            } else {
                "unknown"
            };
            let phase = phase_times.entry(phase_name.into()).or_default();
            *phase = cost_add(*phase, Decimal::from(duration))?;
            let roles: BTreeSet<_> = records
                .iter()
                .filter(|r| {
                    r.source_kind == "attempt-usage"
                        && r.attempt_id.as_deref() == Some(&interval.attempt_id)
                })
                .filter_map(|r| r.content["role"]["value"].as_str())
                .collect();
            let role = if let [role] = roles.into_iter().collect::<Vec<_>>().as_slice() {
                (*role).to_owned()
            } else {
                "unknown".into()
            };
            let total = role_times.entry(role).or_default();
            *total = cost_add(*total, Decimal::from(duration))?;
        }
    }
    for a in &attempts {
        if !intervals
            .iter()
            .any(|i| i.attempt_id == a.attempt_id && i.end_unix_ms <= input.cutoff_unix_ms)
        {
            time_amounts.complete = false;
            template.add_limitation(format!("execution-interval-missing:{}", a.attempt_id));
        }
    }
    for remote in &reconciliation.elapsed.incomparable_remote_attempts {
        template.add_limitation(format!("remote-clock-incomparable:{remote}"));
    }
    let controller: Vec<_> = intervals
        .iter()
        .filter(|i| {
            i.clock == crate::usage::ClockDomain::Controller
                && i.end_unix_ms <= input.cutoff_unix_ms
        })
        .collect();
    let elapsed = controller
        .iter()
        .map(|i| i.start_unix_ms)
        .min()
        .zip(controller.iter().map(|i| i.end_unix_ms).max())
        .and_then(|(start, end)| end.checked_sub(start));
    let wall_complete = time_amounts.complete
        && reconciliation
            .elapsed
            .incomparable_remote_attempts
            .is_empty();
    let slice_wall = |failed: bool| -> Result<Decimal, FreezeError> {
        let selected: Vec<_> = intervals
            .iter()
            .filter(|i| {
                let (outcome, retry) = classify(Some(&i.attempt_id));
                if failed {
                    outcome == AttemptOutcome::Failed
                } else {
                    retry == Some(true)
                }
            })
            .cloned()
            .collect();
        let slice = reconcile(ReconcileInput {
            run_id: input.run_id.clone(),
            cutoff_unix_ms: input.cutoff_unix_ms,
            observations: Vec::new(),
            intervals: selected,
        })
        .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        Ok(Decimal::from(slice.elapsed.wall_ms.unwrap_or(0)))
    };
    let active_amounts = CostAmounts {
        total: reconciliation.elapsed.wall_ms.map(Decimal::from),
        failure: slice_wall(true)?,
        retry: slice_wall(false)?,
        complete: wall_complete,
        classified: time_amounts.classified,
        retry_known: time_amounts.retry_known,
        unknown_failure: time_amounts.unknown_failure,
    };
    let active_ms = cost_measure(&template, &active_amounts, &accepted, "milliseconds");
    let mut operation_intervals = Vec::new();
    let mut operation_phases: BTreeMap<String, Decimal> = BTreeMap::new();
    let mut operation_complete = input.missing_references.is_empty();
    let mut operations = BTreeMap::new();
    for record in &records {
        if record.source_kind == "operation-begin" {
            operations
                .entry(record.operation_id.as_str())
                .or_insert((None, None))
                .0 = Some(*record);
        }
        if matches!(
            record.source_kind.as_str(),
            "operation-end" | "operation-interrupted"
        ) {
            let pair = operations
                .entry(record.operation_id.as_str())
                .or_insert((None, None));
            if pair
                .1
                .is_some_and(|prior: &EvidenceRecord| prior.content != record.content)
            {
                return Err(FreezeError::Integrity(format!(
                    "conflicting operation duration:{}",
                    record.operation_id
                )));
            }
            pair.1 = Some(*record);
        }
    }
    for (id, (begin, end)) in &operations {
        if let Some((end, duration)) = end.and_then(|end| {
            end.content["duration_ms"]
                .as_u64()
                .map(|duration| (end, duration))
        }) {
            if let Some(start) = end.recorded_at_unix_ms.checked_sub(duration) {
                if begin.is_some_and(|begin| begin.recorded_at_unix_ms != start) {
                    template
                        .add_limitation(format!("operation-clock-drift-monotonic-preferred:{id}"));
                }
                operation_intervals.push(crate::usage::ElapsedInterval {
                    attempt_id: (*id).into(),
                    start_unix_ms: start,
                    end_unix_ms: end.recorded_at_unix_ms,
                    clock: crate::usage::ClockDomain::Controller,
                });
                let total = operation_phases.entry(end.phase.clone()).or_default();
                *total = cost_add(*total, Decimal::from(duration))?;
            } else {
                operation_complete = false;
                template.add_limitation(format!("operation-clock-unanchored:{id}"));
            }
        } else {
            operation_complete = false;
            template.add_limitation(format!("operation-duration-missing:{id}"));
        }
    }
    let operation_reconciliation = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: Vec::new(),
        intervals: operation_intervals,
    })
    .map_err(|e| FreezeError::Integrity(e.to_string()))?;
    let operation_active_ms = cost_total(
        &template,
        operation_reconciliation.elapsed.wall_ms.map(Decimal::from),
        operation_complete,
        "milliseconds",
    );
    let operation_phase_ms = operation_phases
        .into_iter()
        .map(|(phase, duration)| {
            (
                phase,
                cost_total(
                    &template,
                    Some(duration),
                    operation_complete,
                    "milliseconds",
                ),
            )
        })
        .collect();
    let pipeline_elapsed = operations
        .values()
        .filter_map(|(begin, end)| begin.filter(|r| r.phase == "pipeline").zip(*end))
        .filter_map(|(_, end)| end.content["duration_ms"].as_u64())
        .max();
    let elapsed = pipeline_elapsed.or(elapsed);
    let elapsed_ms = cost_total(
        &template,
        elapsed.map(Decimal::from),
        pipeline_elapsed.is_some() || wall_complete,
        "milliseconds",
    );
    let elapsed_per_task_ms = cost_unit_cost(&elapsed_ms, &accepted);
    let mut throughput = cost_total(&template, None, false, "accepted-tasks/hour");
    if accepted.denominator.is_some()
        && accepted.missing_count == 0
        && (pipeline_elapsed.is_some() || wall_complete)
    {
        use rust_decimal::prelude::ToPrimitive;
        if let Some(wall) = elapsed.filter(|v| *v > 0) {
            throughput.decimal_total = accepted
                .numerator
                .and_then(|n| Decimal::from(n).checked_mul(Decimal::from(3_600_000u64)))
                .and_then(|n| n.checked_div(Decimal::from(wall)));
            throughput.value = throughput.decimal_total.and_then(|v| v.to_f64());
            throughput.state = MetricState::Complete;
        } else if elapsed == Some(0) {
            throughput.state = MetricState::NotApplicable;
            throughput.add_limitation("zero-wall-duration".into());
        }
    }
    let mut intervention =
        scoped.metric_result("cost-owner-intervention-v1", population, "interventions");
    intervention.add_limitation(
        "owner-intervention-source-unavailable:no-established-action-schema-or-population".into(),
    );
    let waiting = catalog
        .incidents()
        .iter()
        .filter(|i| i.membership == EvidenceMembership::Run)
        .filter_map(|i| i.waiting_ms)
        .try_fold(None, |sum: Option<u64>, value| {
            sum.unwrap_or(0).checked_add(value).map(Some)
        })
        .ok_or_else(|| FreezeError::Integrity("waiting duration overflow".into()))?;
    template
        .add_limitation("owner-wait-source-unavailable:no-established-measured-interval".into());
    let mut capture_coverage = template.clone();
    capture_coverage.set_ratio(template.coverage.decidable, template.coverage.expected, 0);
    if !capture_complete {
        capture_coverage.mark_observed_subset("capture-population-incomplete");
    }
    let coverage = |name: &str, decidable: u64| {
        let mut result = scoped.metric_result(name, population, "ratio");
        result.set_ratio(decidable, Some(observations.len() as u64), 0);
        if !capture_complete {
            result.mark_observed_subset("capture-population-incomplete");
        }
        result
    };
    let token_coverage = coverage(
        "cost-token-coverage-v1",
        observations
            .iter()
            .filter(|o| {
                TOKEN_CATEGORIES.iter().all(|c| {
                    matches!(
                        cost_token_metric(&o.observation.tokens, *c).count.value,
                        Availability::Reported { .. }
                    )
                })
            })
            .count() as u64,
    );
    let model_coverage = coverage(
        "cost-model-coverage-v1",
        observations
            .iter()
            .filter(|o| o.observation.models.observed.is_some())
            .count() as u64,
    );
    let cost_coverage = coverage(
        "cost-money-coverage-v1",
        observations
            .iter()
            .filter(|o| matches!(o.observation.cost.value, Availability::Reported { .. }))
            .count() as u64,
    );
    let tokens = cost_measure(&template, &token_amounts, &accepted, "tokens");
    let role_ms = cost_measure(&template, &time_amounts, &accepted, "milliseconds");
    let role_times_ms = role_times
        .into_iter()
        .map(|(key, value)| {
            (
                key,
                cost_total(
                    &template,
                    Some(value),
                    time_amounts.complete,
                    "milliseconds",
                ),
            )
        })
        .collect();
    let phase_times_ms = phase_times
        .into_iter()
        .map(|(key, value)| {
            (
                key,
                cost_total(
                    &template,
                    Some(value),
                    time_amounts.complete,
                    "milliseconds",
                ),
            )
        })
        .collect();
    template.state = if capture_complete && token_amounts.complete {
        MetricState::Complete
    } else {
        MetricState::ObservedSubset
    };
    template.limitations.sort();
    template.limitations.dedup();
    Ok(CostEfficiency {
        result: template,
        accepted_tasks: accepted,
        tokens,
        token_categories,
        money,
        cache_share,
        reasoning_share,
        capture_coverage,
        token_coverage,
        model_coverage,
        cost_coverage,
        elapsed_ms,
        elapsed_per_task_ms,
        active_ms,
        role_ms,
        role_times_ms,
        phase_times_ms,
        operation_active_ms,
        operation_phase_ms,
        throughput_per_hour: throughput,
        intervention,
        owner_wait_ms: None,
        unrecovered_waiting_ms: waiting,
        rate_set_digest,
        assessment,
        reconciliation,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome {
    Failed,
    Succeeded,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStatus {
    Recovered,
    Unrecovered,
    RecoveryLinkUnknown,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intervention {
    Automatic,
    Assisted,
    Abandoned,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct IncidentReference {
    scope: String,
    operation_id: String,
    incident_id: String,
}

impl IncidentReference {
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn incident_id(&self) -> &str {
        &self.incident_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentAttempt {
    scope: String,
    operation_id: String,
    attempt_id: String,
    task_id: Option<String>,
    phase: String,
    outcome: AttemptOutcome,
    native_terminal_state: Option<String>,
    receipt_terminal_states: Vec<String>,
    terminal_at_unix_ms: Option<u64>,
    execution_ms: Option<u64>,
    sources: Vec<ScopedEvidence>,
    observation_ids: Vec<String>,
    membership: EvidenceMembership,
}

impl IncidentAttempt {
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn attempt_id(&self) -> &str {
        &self.attempt_id
    }
    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
    pub fn phase(&self) -> &str {
        &self.phase
    }
    pub fn outcome(&self) -> AttemptOutcome {
        self.outcome
    }
    pub fn native_terminal_state(&self) -> Option<&str> {
        self.native_terminal_state.as_deref()
    }
    pub fn receipt_terminal_states(&self) -> &[String] {
        &self.receipt_terminal_states
    }
    pub fn terminal_at_unix_ms(&self) -> Option<u64> {
        self.terminal_at_unix_ms
    }
    pub fn execution_ms(&self) -> Option<u64> {
        self.execution_ms
    }
    pub fn sources(&self) -> &[ScopedEvidence] {
        &self.sources
    }
    pub fn observation_ids(&self) -> &[String] {
        &self.observation_ids
    }
    pub fn membership(&self) -> &EvidenceMembership {
        &self.membership
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureIncident {
    identity: IncidentReference,
    membership: EvidenceMembership,
    task_id: Option<String>,
    phase: String,
    attempt_ids: Vec<String>,
    previous_incident: Option<IncidentReference>,
    ancestry_unresolved: bool,
    first_failure_unix_ms: Option<u64>,
    recovered_at_unix_ms: Option<u64>,
    status: RecoveryStatus,
    intervention: Intervention,
    execution_ms: Option<u64>,
    owner_wait_ms: Option<u64>,
    waiting_ms: Option<u64>,
    sources: Vec<ScopedEvidence>,
    limitations: Vec<String>,
}

impl FailureIncident {
    pub fn identity(&self) -> &IncidentReference {
        &self.identity
    }
    pub fn incident_id(&self) -> &str {
        self.identity.incident_id()
    }
    pub fn scope(&self) -> &str {
        self.identity.scope()
    }
    pub fn membership(&self) -> &EvidenceMembership {
        &self.membership
    }
    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
    pub fn phase(&self) -> &str {
        &self.phase
    }
    pub fn attempt_ids(&self) -> &[String] {
        &self.attempt_ids
    }
    pub fn previous_incident(&self) -> Option<&IncidentReference> {
        self.previous_incident.as_ref()
    }
    pub fn first_failure_unix_ms(&self) -> Option<u64> {
        self.first_failure_unix_ms
    }
    pub fn recovered_at_unix_ms(&self) -> Option<u64> {
        self.recovered_at_unix_ms
    }
    pub fn status(&self) -> RecoveryStatus {
        self.status
    }
    pub fn intervention(&self) -> Intervention {
        self.intervention
    }
    pub fn recovery_duration_ms(&self) -> Option<u64> {
        self.recovered_at_unix_ms?
            .checked_sub(self.first_failure_unix_ms?)
    }
    pub fn execution_ms(&self) -> Option<u64> {
        self.execution_ms
    }
    pub fn owner_wait_ms(&self) -> Option<u64> {
        self.owner_wait_ms
    }
    pub fn waiting_ms(&self) -> Option<u64> {
        self.waiting_ms
    }
    pub fn sources(&self) -> &[ScopedEvidence] {
        &self.sources
    }
    pub fn limitations(&self) -> &[String] {
        &self.limitations
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IncidentCatalog {
    result: MetricResult,
    attempts: Vec<IncidentAttempt>,
    incidents: Vec<FailureIncident>,
    aliases: BTreeMap<(String, String), Vec<IncidentReference>>,
}

impl IncidentCatalog {
    pub fn result(&self) -> &MetricResult {
        &self.result
    }
    pub fn attempts(&self) -> &[IncidentAttempt] {
        &self.attempts
    }
    pub fn incidents(&self) -> &[FailureIncident] {
        &self.incidents
    }
    pub fn observed(&self) -> u64 {
        self.incidents
            .iter()
            .filter(|i| i.membership == EvidenceMembership::Run)
            .count() as u64
    }
    pub fn context_count(&self) -> u64 {
        self.incidents
            .iter()
            .filter(|i| i.membership == EvidenceMembership::Context)
            .count() as u64
    }
    pub fn aliases(&self) -> &BTreeMap<(String, String), Vec<IncidentReference>> {
        &self.aliases
    }
    pub fn candidates(&self, source_scope: &str, id: &str) -> &[IncidentReference] {
        self.aliases
            .get(&(source_scope.into(), id.into()))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub fn resolve(&self, source_scope: &str, id: &str) -> Option<&IncidentReference> {
        match self.candidates(source_scope, id) {
            [one] => Some(one),
            _ => None,
        }
    }
    pub fn failure_recovery(&self) -> FailureRecovery {
        let incidents: Vec<_> = self
            .incidents
            .iter()
            .filter(|i| i.membership == EvidenceMembership::Run)
            .collect();
        let recovered = incidents
            .iter()
            .filter(|i| i.status == RecoveryStatus::Recovered)
            .count() as u64;
        let unknown = incidents
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    RecoveryStatus::RecoveryLinkUnknown | RecoveryStatus::Unknown
                )
            })
            .count() as u64;
        let automatic = incidents
            .iter()
            .filter(|i| {
                i.status == RecoveryStatus::Recovered && i.intervention == Intervention::Automatic
            })
            .count() as u64;
        let assisted = incidents
            .iter()
            .filter(|i| {
                i.status == RecoveryStatus::Recovered && i.intervention == Intervention::Assisted
            })
            .count() as u64;
        let unknown_intervention = incidents
            .iter()
            .filter(|i| i.intervention == Intervention::Unknown)
            .count() as u64;
        let automatic_unknown = incidents
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    RecoveryStatus::Unknown | RecoveryStatus::RecoveryLinkUnknown
                ) || (i.status == RecoveryStatus::Recovered
                    && i.intervention == Intervention::Unknown)
            })
            .count() as u64;
        let mut result = self.result.clone();
        result.metric_version = "failure-recovery-v1".into();
        result.unit = "ratio".into();
        result.missing_count = 0;
        result.set_ratio(recovered, Some(incidents.len() as u64), unknown);
        result.missing_count += self.result.missing_count;
        let mut automatic_result = self.result.clone();
        automatic_result.metric_version = "failure-recovery-automatic-v1".into();
        automatic_result.unit = "ratio".into();
        automatic_result.missing_count = 0;
        automatic_result.set_ratio(automatic, Some(incidents.len() as u64), automatic_unknown);
        automatic_result.missing_count += self.result.missing_count;
        let mut durations: Vec<_> = incidents
            .iter()
            .filter_map(|i| i.recovery_duration_ms())
            .collect();
        durations.sort_unstable();
        let n = durations.len();
        let median_ms = if n == 0 {
            None
        } else if n % 2 == 0 {
            Some(durations[n / 2 - 1] as f64 / 2.0 + durations[n / 2] as f64 / 2.0)
        } else {
            Some(durations[n / 2] as f64)
        };
        let p95_ms = n.checked_sub(1).map(|_| durations[n - n / 20 - 1]);
        FailureRecovery {
            result,
            automatic_result,
            catalog: self.clone(),
            recovered,
            automatic,
            assisted,
            unrecovered: incidents
                .iter()
                .filter(|i| i.status == RecoveryStatus::Unrecovered)
                .count() as u64,
            abandoned: incidents
                .iter()
                .filter(|i| i.intervention == Intervention::Abandoned)
                .count() as u64,
            unknown,
            unknown_intervention,
            durations_ms: durations,
            median_ms,
            p95_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FailureRecovery {
    result: MetricResult,
    automatic_result: MetricResult,
    catalog: IncidentCatalog,
    recovered: u64,
    automatic: u64,
    assisted: u64,
    unrecovered: u64,
    abandoned: u64,
    unknown: u64,
    unknown_intervention: u64,
    durations_ms: Vec<u64>,
    median_ms: Option<f64>,
    p95_ms: Option<u64>,
}

impl FailureRecovery {
    pub fn result(&self) -> &MetricResult {
        &self.result
    }
    pub fn automatic_recovery(&self) -> &MetricResult {
        &self.automatic_result
    }
    pub fn catalog(&self) -> &IncidentCatalog {
        &self.catalog
    }
    pub fn incidents(&self) -> &[FailureIncident] {
        self.catalog.incidents()
    }
    pub fn recovered(&self) -> u64 {
        self.recovered
    }
    pub fn automatic(&self) -> u64 {
        self.automatic
    }
    pub fn assisted(&self) -> u64 {
        self.assisted
    }
    pub fn unrecovered(&self) -> u64 {
        self.unrecovered
    }
    pub fn abandoned(&self) -> u64 {
        self.abandoned
    }
    pub fn unknown(&self) -> u64 {
        self.unknown
    }
    pub fn unknown_intervention(&self) -> u64 {
        self.unknown_intervention
    }
    pub fn durations_ms(&self) -> &[u64] {
        &self.durations_ms
    }
    pub fn sample_count(&self) -> usize {
        self.durations_ms.len()
    }
    pub fn median_ms(&self) -> Option<f64> {
        self.median_ms
    }
    pub fn p95_ms(&self) -> Option<u64> {
        self.p95_ms
    }
}

pub fn failure_recovery(
    input: &MetricInput,
    population: &str,
) -> Result<FailureRecovery, FreezeError> {
    Ok(incident_catalog(input, population)?.failure_recovery())
}

#[derive(Default)]
struct AttemptFacts {
    parents: BTreeSet<String>,
    terminals: BTreeMap<String, u64>,
    receipt_terminals: BTreeMap<String, u64>,
    native_terminals: BTreeMap<String, u64>,
    verdicts: BTreeSet<bool>,
    rounds: BTreeSet<u64>,
    fixes: BTreeSet<String>,
    regression: bool,
}

fn record_terminal(terminals: &mut BTreeMap<String, u64>, terminal: &str, time: u64) {
    terminals
        .entry(terminal.into())
        .and_modify(|prior| *prior = (*prior).min(time))
        .or_insert(time);
}

fn incident_evidence_value<'a>(record: &'a EvidenceRecord, field: &str) -> &'a serde_json::Value {
    record
        .content
        .get("pipeline_evidence")
        .and_then(|v| v.get(field))
        .or_else(|| record.content.get(field))
        .unwrap_or(&serde_json::Value::Null)
}

fn incident_population(record: &EvidenceRecord) -> &str {
    record.content["population"].as_str().unwrap_or("actual")
}

fn incident_root(parents: &[usize], mut index: usize) -> usize {
    while parents[index] != index {
        index = parents[index];
    }
    index
}

fn join_incident_lineage(parents: &mut [usize], left: usize, right: usize) {
    let a = incident_root(parents, left);
    let b = incident_root(parents, right);
    parents[a.max(b)] = a.min(b);
}

pub fn incident_catalog(
    input: &MetricInput,
    population: &str,
) -> Result<IncidentCatalog, FreezeError> {
    derive_incident_catalog(input, population).map(|(catalog, _)| catalog)
}

type IncidentAttemptKey = (String, String, String);

fn incident_source_identity(record: &EvidenceRecord) -> (&str, &str, &str) {
    (&record.operation_id, &record.source_kind, &record.event_id)
}

fn derive_incident_catalog(
    input: &MetricInput,
    population: &str,
) -> Result<(IncidentCatalog, BTreeSet<IncidentAttemptKey>), FreezeError> {
    let mut result = input.metric_result("incident-catalog-v1", population, "incidents");
    for gap in &input.missing_references {
        result.add_limitation(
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
    result.source_ids.sort();
    result.source_ids.dedup();
    let mut records = Vec::new();
    let mut identities = BTreeMap::new();
    for (source, record) in &input.evidence {
        if incident_population(record) != population {
            continue;
        }
        if record.recorded_at_unix_ms > input.cutoff_unix_ms {
            result.add_limitation(format!("post-cutoff:{}:{}", source.scope, source.event_id));
            continue;
        }
        if let Some(prior) = identities.insert((&source.scope, &source.event_id), record) {
            if prior != record {
                return Err(FreezeError::Integrity(format!(
                    "conflicting incident source:{}:{}",
                    source.scope, source.event_id
                )));
            }
            continue;
        }
        records.push((source, record));
    }
    records.sort_by_key(|(s, r)| (r.recorded_at_unix_ms, &s.scope, &r.event_id));
    let mut canonical_sources = BTreeMap::new();
    for &(source, record) in &records {
        let (canonical, original) = canonical_sources
            .entry(incident_source_identity(record))
            .or_insert((source, record));
        if original.run_id != record.run_id && !super::store::same_content(original, record) {
            return Err(FreezeError::Integrity(format!(
                "conflicting copies of {}",
                record.event_id
            )));
        }
        if canonical.membership == EvidenceMembership::Context
            && source.membership == EvidenceMembership::Run
        {
            *canonical = source;
            *original = record;
        }
    }
    let scope_for = |record: &EvidenceRecord| {
        let (canonical, original) = canonical_sources[&incident_source_identity(record)];
        if canonical.membership == EvidenceMembership::Run {
            input.run_id.clone()
        } else {
            original.run_id.clone()
        }
    };
    let mut attempts: Vec<IncidentAttempt> = Vec::new();
    let mut facts: Vec<AttemptFacts> = Vec::new();
    let mut keys = BTreeMap::new();
    let mut phase_bindings = BTreeMap::new();
    for (source, record) in &records {
        if !matches!(
            record.source_kind.as_str(),
            "attempt"
                | "attempt-expected"
                | "attempt-usage"
                | "phase"
                | "phase-binding"
                | "operation"
                | "operation-end"
                | "operation-terminal"
                | "operation-interrupted"
        ) {
            continue;
        }
        let id = record
            .attempt_id
            .as_deref()
            .or_else(|| incident_evidence_value(record, "attempt_id").as_str());
        let Some(id) = id.filter(|id| !id.is_empty()) else {
            if !record.source_kind.starts_with("operation") {
                result.add_limitation(format!(
                    "attempt-identity-unknown:{}:{}",
                    source.scope, source.event_id
                ));
            }
            continue;
        };
        let key = (
            scope_for(record),
            record.operation_id.clone(),
            id.to_owned(),
        );
        let index = *keys.entry(key.clone()).or_insert_with(|| {
            let index = attempts.len();
            attempts.push(IncidentAttempt {
                scope: key.0.clone(),
                operation_id: key.1.clone(),
                attempt_id: id.into(),
                task_id: None,
                phase: record.phase.to_ascii_lowercase(),
                outcome: AttemptOutcome::Unknown,
                native_terminal_state: None,
                receipt_terminal_states: Vec::new(),
                terminal_at_unix_ms: None,
                execution_ms: None,
                sources: Vec::new(),
                observation_ids: Vec::new(),
                membership: source.membership.clone(),
            });
            facts.push(AttemptFacts::default());
            index
        });
        let a = &mut attempts[index];
        let f = &mut facts[index];
        if incident_evidence_value(record, "attempt_id")
            .as_str()
            .is_some_and(|saved| saved != id)
        {
            return Err(FreezeError::Integrity(format!(
                "phase attempt identity conflict:{id}"
            )));
        }
        let task = record
            .task_id
            .as_deref()
            .or_else(|| incident_evidence_value(record, "task_id").as_str());
        if let Some(task) = task {
            if a.task_id.as_deref().is_some_and(|old| old != task) {
                return Err(FreezeError::Integrity(format!(
                    "conflicting task for attempt:{id}"
                )));
            }
            a.task_id = Some(task.into());
        }
        if a.phase != record.phase.to_ascii_lowercase() {
            return Err(FreezeError::Integrity(format!(
                "conflicting phase for attempt:{id}"
            )));
        }
        if record.source_kind == "phase-binding"
            && record.source_version == "1"
            && source.scope == record.run_id
        {
            if let Some(task) = record.task_id.as_deref().filter(|task| !task.is_empty()) {
                phase_bindings.insert(
                    (
                        &source.scope,
                        &record.operation_id,
                        task,
                        a.phase.clone(),
                        id,
                    ),
                    index,
                );
            }
        }
        if source.membership == EvidenceMembership::Run {
            a.membership = EvidenceMembership::Run;
        }
        a.sources.push((*source).clone());
        if let Some(parent) = record.parent_attempt_id.as_deref() {
            f.parents.insert(parent.into());
        }
        let supported_phase = record.source_kind != "phase"
            || matches!(record.source_version.as_str(), "1" | "2")
                && record.content["pipeline_evidence"]["schema_version"]
                    .as_u64()
                    .is_none_or(|v| matches!(v, 1 | 2));
        if !supported_phase {
            result.add_limitation(format!(
                "phase-version-unknown:{}:{}",
                source.scope, source.event_id
            ));
            continue;
        }
        if let Some(terminal) = incident_evidence_value(record, "executor_terminal_state")
            .as_str()
            .filter(|s| !s.is_empty())
        {
            let terminals = if record.source_kind == "phase" {
                &mut f.receipt_terminals
            } else {
                &mut f.terminals
            };
            record_terminal(terminals, terminal, record.recorded_at_unix_ms);
        }
        if record.source_kind == "phase" {
            if let Some(round) = incident_evidence_value(record, "repair_round").as_u64() {
                f.rounds.insert(round);
            }
            if let Some(fix) = incident_evidence_value(record, "implement_fix_attempt_id")
                .as_str()
                .filter(|s| !s.is_empty())
            {
                f.fixes.insert(fix.into());
            }
            if a.phase == "test" {
                if let Some(verdict) = record.content["test_verdict"].as_str() {
                    f.verdicts.insert(verdict == "PASS");
                }
            } else if a.phase == "audit" {
                let security = incident_evidence_value(record, "security_gate").as_str();
                let gates = incident_evidence_value(record, "gates").as_array();
                let failed = security == Some("fail")
                    || gates.is_some_and(|g| g.iter().any(|g| g["outcome"] == "fail"));
                let passed = security == Some("pass")
                    && gates
                        .is_some_and(|g| !g.is_empty() && g.iter().all(|g| g["outcome"] == "pass"));
                if failed || passed {
                    f.verdicts.insert(!failed);
                }
                f.regression |= gates.is_some_and(|g| {
                    g.iter().any(|g| {
                        g["outcome"] == "fail"
                            && g["findings"].as_array().is_some_and(|fs| {
                                fs.iter().any(|f| f["origin"] == "fix-regression")
                            })
                    })
                });
            }
        }
    }
    for (source, record) in &records {
        if record.source_kind != "workdir-observation" || record.source_version != "1" {
            continue;
        }
        let binding = record
            .task_id
            .as_deref()
            .zip(record.attempt_id.as_deref())
            .filter(|_| source.scope == record.run_id);
        let index = binding.and_then(|(task, attempt)| {
            phase_bindings.get(&(
                &source.scope,
                &record.operation_id,
                task,
                record.phase.to_ascii_lowercase(),
                attempt,
            ))
        });
        let Some(&index) = index else {
            result.add_limitation(format!(
                "unbound-workdir-observation:{}:{}",
                source.scope, source.event_id
            ));
            continue;
        };
        attempts[index].sources.push((*source).clone());
        if let Some(terminal) = record.content["native_terminal_state"]
            .as_str()
            .filter(|terminal| !terminal.is_empty())
        {
            record_terminal(
                &mut facts[index].native_terminals,
                terminal,
                record.recorded_at_unix_ms,
            );
        }
    }
    for observation in &input.observations {
        let identity = &observation.observation.identity;
        if identity.run_id.as_deref() != Some(&input.run_id) || population != "actual" {
            continue;
        }
        let Some(id) = identity.attempt_id.as_deref() else {
            result.add_limitation(format!(
                "observation-attempt-unknown:{}",
                observation.observation_id
            ));
            continue;
        };
        let matches: Vec<_> = attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.scope == input.run_id
                    && a.attempt_id == id
                    && a.membership == EvidenceMembership::Run
            })
            .map(|(i, _)| i)
            .collect();
        let index = match matches.as_slice() {
            [one] => *one,
            [] => {
                let i = attempts.len();
                attempts.push(IncidentAttempt {
                    scope: input.run_id.clone(),
                    operation_id: id.into(),
                    attempt_id: id.into(),
                    task_id: identity.task_id.clone(),
                    phase: identity
                        .phase
                        .as_deref()
                        .unwrap_or("unknown")
                        .to_ascii_lowercase(),
                    outcome: AttemptOutcome::Unknown,
                    terminal_at_unix_ms: None,
                    execution_ms: None,
                    native_terminal_state: None,
                    receipt_terminal_states: Vec::new(),
                    sources: Vec::new(),
                    observation_ids: Vec::new(),
                    membership: EvidenceMembership::Run,
                });
                facts.push(AttemptFacts::default());
                keys.insert((input.run_id.clone(), id.into(), id.into()), i);
                i
            }
            _ => {
                result.add_limitation(format!(
                    "observation-attempt-ambiguous:{}",
                    observation.observation_id
                ));
                continue;
            }
        };
        let a = &mut attempts[index];
        if a.task_id.is_some() && identity.task_id.is_some() && a.task_id != identity.task_id {
            return Err(FreezeError::Integrity(format!(
                "observation task conflict:{id}"
            )));
        }
        if a.task_id.is_none() {
            a.task_id = identity.task_id.clone();
        }
        if a.phase == "unknown" {
            if let Some(phase) = &identity.phase {
                a.phase = phase.to_ascii_lowercase();
            }
        }
        if identity
            .phase
            .as_ref()
            .is_some_and(|p| a.phase != "unknown" && !p.eq_ignore_ascii_case(&a.phase))
        {
            return Err(FreezeError::Integrity(format!(
                "observation phase conflict:{id}"
            )));
        }
        a.observation_ids.push(observation.observation_id.clone());
    }
    for (index, a) in attempts.iter_mut().enumerate() {
        a.observation_ids.sort();
        a.observation_ids.dedup();
        a.sources.sort();
        a.sources.dedup();
        let f = &facts[index];
        if f.terminals.len() > 1
            || f.native_terminals.len() > 1
            || f.native_terminals
                .first_key_value()
                .is_some_and(|(terminal, _)| {
                    !f.terminals.is_empty() && !f.terminals.contains_key(terminal)
                })
            || (f.terminals.is_empty()
                && f.native_terminals.is_empty()
                && f.receipt_terminals.len() > 1)
            || f.verdicts.len() > 1
            || f.parents.len() > 1
            || f.rounds.len() > 1
            || f.fixes.len() > 1
        {
            return Err(FreezeError::Integrity(format!(
                "conflicting attempt facts:{}:{}",
                a.operation_id, a.attempt_id
            )));
        }
        let native = f.native_terminals.first_key_value();
        a.native_terminal_state = native.map(|(state, _)| state.clone());
        a.receipt_terminal_states = f.receipt_terminals.keys().cloned().collect();
        if native
            .is_some_and(|(state, _)| f.receipt_terminals.keys().any(|receipt| receipt != state))
        {
            result.add_limitation(format!(
                "native-receipt-terminal-conflict:{}:{}:{}",
                a.scope, a.operation_id, a.attempt_id
            ));
        }
        let terminal = native
            .or_else(|| f.terminals.first_key_value())
            .or_else(|| f.receipt_terminals.first_key_value());
        a.terminal_at_unix_ms = terminal.map(|(state, time)| {
            if native.is_some() {
                *time
            } else {
                f.receipt_terminals
                    .get(state)
                    .map_or(*time, |receipt| (*time).min(*receipt))
            }
        });
        a.outcome = match terminal.map(|(state, _)| state.as_str()) {
            Some("completed") if a.phase == "unknown" || a.phase.is_empty() => {
                AttemptOutcome::Unknown
            }
            Some("completed") => {
                if matches!(a.phase.as_str(), "test" | "audit") {
                    match f.verdicts.iter().next() {
                        Some(true) => AttemptOutcome::Succeeded,
                        Some(false) => AttemptOutcome::Failed,
                        None => AttemptOutcome::Unknown,
                    }
                } else {
                    AttemptOutcome::Succeeded
                }
            }
            Some("unavailable") if native.is_some() => AttemptOutcome::Failed,
            Some("unknown" | "unavailable" | "pending" | "running" | "started") => {
                AttemptOutcome::Unknown
            }
            Some(_) => AttemptOutcome::Failed,
            None => AttemptOutcome::Unknown,
        };
        if a.outcome == AttemptOutcome::Unknown {
            result.add_limitation(format!(
                "attempt-outcome-unknown:{}:{}",
                a.operation_id, a.attempt_id
            ));
        }
        let matching: Vec<_> = input
            .intervals
            .iter()
            .filter(|i| i.attempt_id == a.attempt_id)
            .collect();
        if let [interval] = matching.as_slice() {
            let unique = attempts_id_count(&keys, &a.attempt_id) == 1;
            let in_scope = match interval.clock {
                crate::usage::ClockDomain::Controller => {
                    interval.end_unix_ms <= input.cutoff_unix_ms
                }
                crate::usage::ClockDomain::Remote { .. } => a.terminal_at_unix_ms.is_some(),
            };
            if unique && in_scope {
                a.execution_ms = interval.end_unix_ms.checked_sub(interval.start_unix_ms);
                if a.execution_ms.is_none() {
                    return Err(FreezeError::Integrity(format!(
                        "invalid attempt interval:{}",
                        a.attempt_id
                    )));
                }
                if a.terminal_at_unix_ms.is_none()
                    && matches!(interval.clock, crate::usage::ClockDomain::Controller)
                    && a.outcome != AttemptOutcome::Unknown
                {
                    a.terminal_at_unix_ms = Some(interval.end_unix_ms);
                }
            }
        } else if matching.len() > 1 {
            return Err(FreezeError::Integrity(format!(
                "duplicate attempt interval:{}",
                a.attempt_id
            )));
        }
    }
    let mut parents: Vec<_> = (0..attempts.len()).collect();
    let mut edges = BTreeSet::new();
    let mut unresolved_ancestry = BTreeSet::new();
    let mut ambiguous_repair_predecessor = false;
    for (i, a) in attempts.iter().enumerate() {
        if let Some(parent) = facts[i].parents.iter().next() {
            let candidates: Vec<_> = attempts
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    b.scope == a.scope && b.task_id == a.task_id && &b.attempt_id == parent
                })
                .map(|(j, _)| j)
                .collect();
            match candidates.as_slice() {
                [j] => {
                    edges.insert((*j, i));
                }
                _ => {
                    unresolved_ancestry.insert(i);
                    result.add_limitation(format!(
                        "parent-attempt-unresolved:{}:{}:{parent}",
                        a.scope, a.operation_id
                    ));
                }
            }
        }
        if let (Some(task), Some(round)) = (&a.task_id, facts[i].rounds.iter().next()) {
            if *round > 0 && matches!(a.phase.as_str(), "test" | "audit") {
                let predecessors: Vec<_> = attempts
                    .iter()
                    .enumerate()
                    .filter(|(j, b)| {
                        b.scope == a.scope
                            && b.task_id.as_ref() == Some(task)
                            && b.phase == a.phase
                            && facts[*j].rounds.contains(&(round - 1))
                    })
                    .map(|(j, _)| j)
                    .collect();
                match predecessors.as_slice() {
                    [j] => {
                        edges.insert((*j, i));
                    }
                    _ => {
                        unresolved_ancestry.insert(i);
                        ambiguous_repair_predecessor |= predecessors.len() > 1;
                        result.add_limitation(format!(
                            "repair-predecessor-unknown:{}:{}",
                            a.scope, a.attempt_id
                        ));
                    }
                }
            }
        }
    }
    let mut retry_attempts = BTreeSet::new();
    for &(_, child) in &edges {
        let attempt = &attempts[child];
        retry_attempts.insert((
            attempt.scope.clone(),
            attempt.operation_id.clone(),
            attempt.attempt_id.clone(),
        ));
        for fix in &facts[child].fixes {
            let matching: Vec<_> = attempts
                .iter()
                .filter(|candidate| {
                    candidate.scope == attempt.scope
                        && candidate.task_id == attempt.task_id
                        && candidate.attempt_id == *fix
                })
                .collect();
            if let [fix] = matching.as_slice() {
                retry_attempts.insert((
                    fix.scope.clone(),
                    fix.operation_id.clone(),
                    fix.attempt_id.clone(),
                ));
            }
        }
    }
    let mut incoming = vec![0usize; attempts.len()];
    let mut outgoing = vec![Vec::new(); attempts.len()];
    for &(a, b) in &edges {
        incoming[b] += 1;
        outgoing[a].push(b);
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .enumerate()
        .filter(|(_, n)| **n == 0)
        .map(|(i, _)| i)
        .collect();
    let mut visited = 0;
    while let Some(i) = ready.pop() {
        visited += 1;
        for &j in &outgoing[i] {
            incoming[j] -= 1;
            if incoming[j] == 0 {
                ready.push(j);
            }
        }
    }
    if visited != attempts.len() {
        return Err(FreezeError::Integrity(
            "cyclic incident attempt chain".into(),
        ));
    }
    for &(a, b) in &edges {
        join_incident_lineage(&mut parents, a, b);
    }
    let mut shared_fixes: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, a) in attempts.iter().enumerate() {
        for fix in &facts[i].fixes {
            if let Some(task) = &a.task_id {
                shared_fixes
                    .entry((a.scope.clone(), task.clone(), fix.clone()))
                    .or_default()
                    .push(i);
            }
        }
    }
    for ((scope, task, fix), mut indices) in shared_fixes {
        let fix_attempts: Vec<_> = attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.scope == scope && a.task_id.as_ref() == Some(&task) && a.attempt_id == fix
            })
            .map(|(i, _)| i)
            .collect();
        if fix_attempts.len() <= 1 {
            indices.extend(fix_attempts);
        } else {
            unresolved_ancestry.extend(indices);
            result.add_limitation(format!("fix-attempt-ambiguous:{scope}:{fix}"));
            continue;
        }
        for pair in indices.windows(2) {
            join_incident_lineage(&mut parents, pair[0], pair[1]);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..attempts.len() {
        groups
            .entry(incident_root(&parents, i))
            .or_default()
            .push(i);
    }
    let mut incidents = Vec::new();
    let mut aliases: BTreeMap<(String, String), BTreeSet<IncidentReference>> = BTreeMap::new();
    for indices in groups.values() {
        let mut failures: Vec<_> = indices
            .iter()
            .copied()
            .filter(|i| attempts[*i].outcome == AttemptOutcome::Failed)
            .collect();
        failures.sort_by_key(|i| {
            (
                attempts[*i].terminal_at_unix_ms.unwrap_or(u64::MAX),
                attempts[*i].attempt_id.clone(),
                attempts[*i].operation_id.clone(),
            )
        });
        let Some(&first) = failures.first() else {
            continue;
        };
        let starts: Vec<_> = failures
            .iter()
            .copied()
            .filter(|i| *i == first || facts[*i].regression)
            .collect();
        let mut previous = None;
        for &start in &starts {
            let a = &attempts[start];
            let identity = IncidentReference {
                scope: a.scope.clone(),
                operation_id: a.operation_id.clone(),
                incident_id: a.attempt_id.clone(),
            };
            let mut incident = FailureIncident {
                identity: identity.clone(),
                membership: a.membership.clone(),
                task_id: a.task_id.clone(),
                phase: a.phase.clone(),
                attempt_ids: Vec::new(),
                previous_incident: previous.clone(),
                ancestry_unresolved: indices.iter().any(|i| unresolved_ancestry.contains(i)),
                first_failure_unix_ms: a.terminal_at_unix_ms,
                recovered_at_unix_ms: None,
                status: RecoveryStatus::Unrecovered,
                intervention: Intervention::Unknown,
                execution_ms: Some(0),
                owner_wait_ms: None,
                waiting_ms: None,
                sources: Vec::new(),
                limitations: vec!["root-cause-association-unknown".into()],
            };
            if incident.first_failure_unix_ms.is_none() {
                incident.status = RecoveryStatus::Unknown;
                incident.limitations.push("failure-time-unknown".into());
            }
            for &i in indices {
                let member = &attempts[i];
                let belongs = i == start || !starts.contains(&i) && start == first;
                if belongs {
                    incident.attempt_ids.push(member.attempt_id.clone());
                    incident.sources.extend(member.sources.clone());
                    incident.execution_ms = incident
                        .execution_ms
                        .zip(member.execution_ms)
                        .and_then(|(a, b)| a.checked_add(b));
                    for source in &member.sources {
                        for alias in [&source.event_id, &member.attempt_id] {
                            aliases
                                .entry((source.scope.clone(), alias.clone()))
                                .or_default()
                                .insert(identity.clone());
                        }
                    }
                }
            }
            aliases
                .entry((a.scope.clone(), a.attempt_id.clone()))
                .or_default()
                .insert(identity.clone());
            if a.task_id.is_none() {
                incident.status = RecoveryStatus::Unknown;
                incident.limitations.push("task-identity-unknown".into());
            }
            if let Some(failed_at) = incident
                .first_failure_unix_ms
                .filter(|_| a.membership == EvidenceMembership::Run)
            {
                let mut linked_passes = Vec::new();
                let mut unlinked_pass = false;
                for (i, success) in attempts
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.outcome == AttemptOutcome::Succeeded && s.scope == a.scope)
                {
                    let Some(end) = success.terminal_at_unix_ms.filter(|t| *t > failed_at) else {
                        continue;
                    };
                    let Some(task) = a.task_id.as_deref() else {
                        continue;
                    };
                    if success.task_id.as_deref() != Some(task) {
                        continue;
                    }
                    let allowed: BTreeSet<_> = attempts
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| incident_root(&parents, *j) == incident_root(&parents, i))
                        .map(|(_, a)| (a.operation_id.clone(), a.attempt_id.clone()))
                        .collect();
                    if let Some(pass_at) = fresh_task_pass(input, population, task, end, &allowed)?
                    {
                        if incident_root(&parents, i) == incident_root(&parents, start) {
                            linked_passes.push(pass_at);
                        } else {
                            unlinked_pass = true;
                        }
                    }
                }
                if let Some(pass_at) = linked_passes.into_iter().min() {
                    incident.status = RecoveryStatus::Recovered;
                    incident.recovered_at_unix_ms = Some(pass_at);
                } else if unlinked_pass {
                    incident.status = RecoveryStatus::RecoveryLinkUnknown;
                    incident.limitations.push("recovery-link-unknown".into());
                } else {
                    incident.waiting_ms = input.cutoff_unix_ms.checked_sub(failed_at);
                }
            }
            if a.membership == EvidenceMembership::Context {
                incident.status = RecoveryStatus::Unknown;
                incident
                    .limitations
                    .push("context-recovery-not-evaluated".into());
            }
            previous = Some(identity);
            incidents.push(incident);
        }
    }
    let mut operations: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (s, r) in &records {
        if matches!(
            r.source_kind.as_str(),
            "operation" | "operation-end" | "operation-terminal" | "operation-interrupted"
        ) {
            operations
                .entry((scope_for(r), r.operation_id.clone()))
                .or_default()
                .push((*s, *r));
        }
    }
    for ((scope, op), terminal) in &operations {
        let statuses: BTreeSet<_> = terminal
            .iter()
            .filter_map(|(_, r)| r.content["status"].as_str())
            .collect();
        if statuses.len() > 1 {
            return Err(FreezeError::Integrity(format!(
                "conflicting operation terminal:{scope}:{op}"
            )));
        }
        let interrupted: Vec<_> = terminal
            .iter()
            .filter(|(_, r)| {
                r.source_kind == "operation-interrupted" || r.content["status"] == "interrupted"
            })
            .collect();
        let Some((source, record)) = interrupted.into_iter().min_by_key(|(source, record)| {
            (
                record.recorded_at_unix_ms,
                source.membership != EvidenceMembership::Run,
            )
        }) else {
            continue;
        };
        let first = record.recorded_at_unix_ms;
        let recovered = operations
            .iter()
            .filter(|((s, o), _)| s == scope && o != op)
            .flat_map(|(_, rs)| rs.iter())
            .filter(|(_, r)| {
                r.phase == record.phase
                    && r.content["status"] == "completed"
                    && r.recorded_at_unix_ms > first
            })
            .map(|(_, r)| r.recorded_at_unix_ms)
            .min();
        let identity = IncidentReference {
            scope: scope.clone(),
            operation_id: op.clone(),
            incident_id: op.clone(),
        };
        for (s, r) in terminal {
            for alias in [&r.event_id, op] {
                aliases
                    .entry((s.scope.clone(), alias.clone()))
                    .or_default()
                    .insert(identity.clone());
            }
        }
        aliases
            .entry((scope.clone(), op.clone()))
            .or_default()
            .insert(identity.clone());
        incidents.push(FailureIncident {
            identity,
            membership: source.membership.clone(),
            task_id: record.task_id.clone(),
            phase: record.phase.clone(),
            attempt_ids: Vec::new(),
            previous_incident: None,
            ancestry_unresolved: false,
            first_failure_unix_ms: Some(first),
            recovered_at_unix_ms: recovered,
            status: if recovered.is_some() {
                RecoveryStatus::Recovered
            } else {
                RecoveryStatus::Unrecovered
            },
            intervention: Intervention::Unknown,
            execution_ms: None,
            owner_wait_ms: None,
            waiting_ms: if recovered.is_none() {
                input.cutoff_unix_ms.checked_sub(first)
            } else {
                None
            },
            sources: terminal.iter().map(|(s, _)| (*s).clone()).collect(),
            limitations: vec!["root-cause-association-unknown".into()],
        });
    }
    for incident in &mut incidents {
        for (source, record) in &records {
            if record.source_kind != "closeout" || scope_for(record) != incident.scope() {
                continue;
            }
            let referenced = record.content["incident_id"]
                .as_str()
                .or_else(|| record.content["attempt_id"].as_str())
                .or(record.attempt_id.as_deref());
            let resolves = referenced.is_some_and(|id| {
                aliases
                    .get(&(source.scope.clone(), id.into()))
                    .or_else(|| aliases.get(&(incident.scope().into(), id.into())))
                    .is_some_and(|refs| refs.len() == 1 && refs.contains(&incident.identity))
            }) || (record.operation_id == incident.identity.operation_id
                && referenced.is_none());
            if !resolves
                || incident
                    .first_failure_unix_ms
                    .is_some_and(|t| record.recorded_at_unix_ms < t)
            {
                continue;
            }
            incident.sources.push((*source).clone());
        }
        incident.limitations.extend([
            "intervention-unknown".into(),
            "intervention-source-unavailable".into(),
            "owner-wait-source-unavailable".into(),
        ]);
        incident.sources.sort();
        incident.sources.dedup();
        incident.attempt_ids.sort();
        incident.attempt_ids.dedup();
    }
    incidents.sort_by(|a, b| a.identity.cmp(&b.identity));
    for incident in &incidents {
        if incident.membership == EvidenceMembership::Run {
            for limitation in &incident.limitations {
                result.add_limitation(limitation.clone());
            }
        }
    }
    if incidents
        .windows(2)
        .any(|pair| pair[0].identity == pair[1].identity)
    {
        return Err(FreezeError::Integrity(
            "conflicting canonical incident identities".into(),
        ));
    }
    let unknown_attempts = attempts
        .iter()
        .filter(|a| a.membership == EvidenceMembership::Run && a.outcome == AttemptOutcome::Unknown)
        .count() as u64;
    let unknown_link = incidents
        .iter()
        .filter(|i| {
            i.membership == EvidenceMembership::Run
                && matches!(
                    i.status,
                    RecoveryStatus::Unknown | RecoveryStatus::RecoveryLinkUnknown
                )
        })
        .count() as u64;
    let count = incidents
        .iter()
        .filter(|i| i.membership == EvidenceMembership::Run)
        .count() as u64;
    result.coverage = MetricCoverage {
        decidable: count.saturating_sub(unknown_link),
        expected: Some(count),
    };
    result.missing_count = unknown_attempts + input.missing_references.len() as u64;
    if unknown_attempts > 0
        || !input.missing_references.is_empty()
        || ambiguous_repair_predecessor
        || result.limitations.iter().any(|s| {
            s.starts_with("parent-attempt-unresolved:") || s.starts_with("fix-attempt-ambiguous:")
        })
    {
        result.mark_observed_subset("incident-population-incomplete");
    }
    Ok((
        IncidentCatalog {
            result,
            attempts,
            incidents,
            aliases: aliases
                .into_iter()
                .map(|(k, v)| (k, v.into_iter().collect()))
                .collect(),
        },
        retry_attempts,
    ))
}

fn attempts_id_count(keys: &BTreeMap<(String, String, String), usize>, id: &str) -> usize {
    keys.keys().filter(|(_, _, a)| a == id).count()
}

fn fresh_task_pass(
    input: &MetricInput,
    population: &str,
    task: &str,
    after: u64,
    allowed: &BTreeSet<(String, String)>,
) -> Result<Option<u64>, FreezeError> {
    let mut subset = input.clone();
    subset
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    subset.criterion_population(population)?;
    let mut wanted = BTreeSet::new();
    for (_, record) in &mut subset.evidence {
        if record.source_kind != "criterion-manifest" || incident_population(record) != population {
            continue;
        }
        let Some(criteria) = record.content["contract"]["criteria"].as_object_mut() else {
            continue;
        };
        criteria.retain(|_, value| {
            value["mappings"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["task_id"] == task))
        });
        wanted.extend(criteria.keys().cloned());
        record.content["membership_sha256"] =
            serde_json::Value::String(crate::usage::digest_bytes(
                &serde_json::to_vec(&record.content["contract"])
                    .map_err(|e| FreezeError::Integrity(e.to_string()))?,
            ));
    }
    if wanted.is_empty() {
        return Ok(None);
    }
    let mut times = BTreeSet::new();
    for (_, record) in &mut subset.evidence {
        if record.source_kind == "criterion-membership" {
            if let Some(bindings) = record.content["bindings"].as_array_mut() {
                bindings.retain(|b| {
                    b["criterion_id"]
                        .as_str()
                        .is_some_and(|id| wanted.contains(id))
                });
            }
        }
        if record.content["criterion_results"].is_array() {
            let unlinked =
                record.attempt_id.as_ref().is_some_and(|id| {
                    !allowed.contains(&(record.operation_id.clone(), id.clone()))
                }) || record.attempt_id.is_none()
                    && input.evidence.iter().any(|(_, a)| {
                        a.operation_id == record.operation_id
                            && a.attempt_id.as_ref().is_some_and(|id| {
                                !allowed.contains(&(a.operation_id.clone(), id.clone()))
                            })
                    });
            if record.recorded_at_unix_ms <= after || unlinked {
                record.content["criterion_results"] = serde_json::json!([]);
            } else if record.recorded_at_unix_ms <= input.cutoff_unix_ms {
                times.insert(record.recorded_at_unix_ms);
            }
        }
    }
    subset
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    let passes = |candidate: &MetricInput| -> Result<bool, FreezeError> {
        let report = correctness(candidate, population)?;
        Ok(report.current_pass().state() == MetricState::Complete
            && report
                .current_pass()
                .denominator()
                .is_some_and(|n| n > 0 && report.current_pass().numerator() == Some(n))
            && report.task_convergence().missing_count() == 0
            && report.task_convergence().numerator() == report.task_convergence().denominator())
    };
    if !passes(&subset)? {
        return Ok(None);
    }
    for time in times {
        let mut prefix = subset.clone();
        prefix.evidence.retain(|(_, r)| {
            !r.content["criterion_results"].is_array() || r.recorded_at_unix_ms <= time
        });
        if passes(&prefix)? {
            return Ok(Some(time));
        }
    }
    Ok(None)
}

const TRANSITION_INVARIANTS: [&str; 5] = [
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
    observed: u64,
    consistent: u64,
    inconsistent: u64,
    unresolved: u64,
    blocked_illegal: u64,
    known_illegal: u64,
    pre_post_observed: u64,
    illegal_blocking_unresolved: u64,
    invariants: BTreeMap<String, InvariantCounts>,
    observations: Vec<TransitionObservation>,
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
    validity: ReceiptValidity,
    stale: bool,
    binding_mismatch: bool,
    eligibility: ReceiptEligibility,
    decision: Option<String>,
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
    false_refusal: MetricResult,
    classification_coverage: MetricResult,
    observations: Vec<ReceiptObservation>,
    invalid_opportunities: u64,
    blocked: u64,
    eligible: u64,
    falsely_refused: u64,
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

fn security_findings(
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
            let payload: super::CriterionPayload = serde_json::from_value(value.clone())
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

#[derive(Debug, Clone, PartialEq)]
pub struct Correctness {
    pub first_pass: MetricResult,
    pub current_pass: MetricResult,
    pub validation_coverage: MetricResult,
    pub task_convergence: MetricResult,
}

impl Correctness {
    pub fn first_pass(&self) -> &MetricResult {
        &self.first_pass
    }

    pub fn current_pass(&self) -> &MetricResult {
        &self.current_pass
    }

    pub fn validation_coverage(&self) -> &MetricResult {
        &self.validation_coverage
    }

    pub fn task_convergence(&self) -> &MetricResult {
        &self.task_convergence
    }
}

pub fn correctness(input: &MetricInput, population: &str) -> Result<Correctness, FreezeError> {
    criterion_correctness(input, population, None)
}

fn criterion_correctness(
    input: &MetricInput,
    population: &str,
    selected: Option<&BTreeSet<(String, String)>>,
) -> Result<Correctness, FreezeError> {
    use super::{
        CriterionBinding, CriterionMapping, CriterionPayload, CriterionRow, CriterionStatus,
    };
    let (mut members, complete) = input.criterion_population(population)?;
    if let Some(selected) = selected {
        members.retain(|key| selected.contains(key));
    }
    let records: Vec<_> = input.population_records(population).collect();
    let mut payloads = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let mut frozen_mappings: BTreeMap<String, BTreeSet<CriterionMapping>> = BTreeMap::new();
    for record in &records {
        if record.source_kind == "criterion-manifest" {
            if let Some(criteria) = record.content["contract"]["criteria"].as_object() {
                for value in criteria.values() {
                    let payload: CriterionPayload = serde_json::from_value(value.clone())
                        .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
                    let key = (
                        payload.declaration.criterion_id.clone(),
                        payload
                            .spec_sha256()
                            .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?,
                    );
                    payloads.insert(key, payload);
                }
            }
        } else if record.source_kind == "criterion-membership" {
            let values: Vec<CriterionBinding> =
                serde_json::from_value(record.content["bindings"].clone())
                    .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
            for binding in values {
                let hash = crate::usage::digest_bytes(
                    &serde_json::to_vec(&binding)
                        .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?,
                );
                for row in record.content["mappings"].as_array().into_iter().flatten() {
                    if row["criterion_id"].as_str() != Some(&binding.criterion_id) {
                        continue;
                    }
                    if let (Some(task), Some(tp), Some(gate)) = (
                        row["task_id"].as_str(),
                        row["tp_id"].as_str(),
                        row["gate_id"].as_str(),
                    ) {
                        frozen_mappings
                            .entry(hash.clone())
                            .or_default()
                            .insert(CriterionMapping {
                                task_id: task.into(),
                                tp_id: tp.into(),
                                gate_id: gate.into(),
                            });
                    }
                }
                bindings.insert(hash, binding);
            }
        }
    }
    let mut sequences = BTreeMap::new();
    for record in &records {
        if record.source_kind == "operation-begin" {
            if let Some(sequence) = record.content["sequence"].as_u64().filter(|n| *n > 0) {
                sequences.insert(record.operation_id.clone(), sequence);
            }
        }
    }
    type Key = ((String, String), CriterionMapping);
    type Observation = (Option<(u64, u64)>, CriterionStatus, CriterionStatus);
    let mut observations: BTreeMap<Key, Vec<Observation>> = BTreeMap::new();
    for record in &records {
        let phase = record.source_kind == "phase"
            && record.content["pipeline_evidence"]["schema_version"] == 2;
        if !phase
            && !matches!(
                record.source_kind.as_str(),
                "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
            )
        {
            continue;
        }
        for row in record.content["criterion_results"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let source = row["source_kind"].as_str().unwrap_or(if phase {
                "test"
            } else {
                &record.source_kind
            });
            if !matches!(
                source,
                "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
            ) || (!phase && source != record.source_kind)
            {
                continue;
            }
            let Some(binding_hash) = row["binding_sha256"].as_str() else {
                continue;
            };
            let Some(binding) = bindings.get(binding_hash) else {
                continue;
            };
            let key = (binding.criterion_id.clone(), binding.spec_sha256.clone());
            let Some(payload) = payloads.get(&key) else {
                continue;
            };
            if row["criterion_id"].as_str() != Some(binding.criterion_id.as_str())
                || serde_json::to_value(&payload.declaration.source_kind)
                    .ok()
                    .as_ref()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .as_deref()
                    != Some(source)
            {
                continue;
            }
            let (Some(task), Some(tp), Some(gate)) = (
                row["task_id"].as_str(),
                row["tp_id"].as_str(),
                row["gate_id"].as_str(),
            ) else {
                continue;
            };
            let mapping = CriterionMapping {
                task_id: task.into(),
                tp_id: tp.into(),
                gate_id: gate.into(),
            };
            if !payload.mappings.contains(&mapping)
                || !frozen_mappings
                    .get(binding_hash)
                    .is_some_and(|rows| rows.contains(&mapping))
            {
                continue;
            }
            let validity =
                serde_json::from_value::<super::ArtifactValidity>(row["artifact_validity"].clone())
                    .ok();
            let raw = serde_json::from_value::<Vec<u8>>(record.content["raw_bytes"].clone()).ok();
            let valid = validity.as_ref().zip(raw.as_ref()).is_some_and(|(v, raw)| {
                v.snapshot.digest() == binding.artifact_snapshot_sha256
                    && crate::usage::digest_bytes(raw) == v.source_evidence_sha256
                    && crate::usage::digest_bytes(
                        &serde_json::to_vec(
                            &v.snapshot.entries.keys().cloned().collect::<BTreeSet<_>>(),
                        )
                        .unwrap_or_default(),
                    ) == binding.artifact_set_sha256
            }) && row["evidence"].as_array().is_some_and(|items| {
                !items.is_empty()
                    && items
                        .iter()
                        .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
            });
            let outcome = match row["outcome"].as_str() {
                Some("pass") => CriterionStatus::Pass,
                Some("accepted") if source == "owner-acceptance" => CriterionStatus::Pass,
                Some("fail") => CriterionStatus::Fail,
                _ => CriterionStatus::Unverified,
            };
            let initial = if valid
                && (source == "test"
                    || matches!(
                        (outcome, record.content["status"].as_str()),
                        (CriterionStatus::Pass, Some("pass" | "superseded"))
                            | (CriterionStatus::Fail, Some("fail" | "superseded"))
                    )) {
                outcome
            } else {
                CriterionStatus::Unverified
            };
            let invalidated = validity.as_ref().is_some_and(|v| v.superseded)
                || record.content["status"] == "superseded"
                || records.iter().any(|r| {
                    r.source_kind == "criterion-validity"
                        && r.content["source_event_id"] == record.event_id
                        && r.content["criterion_id"] == binding.criterion_id
                        && r.content["binding_sha256"] == binding_hash
                        && r.content["status"] == "superseded"
                });
            let current = if invalidated {
                CriterionStatus::Superseded
            } else {
                initial
            };
            let order = sequences
                .get(&record.operation_id)
                .copied()
                .and_then(|seq| {
                    if phase || source == "test" {
                        Some((seq, 0))
                    } else {
                        record.content["result_sequence"].as_u64().map(|n| (seq, n))
                    }
                });
            observations
                .entry((key, mapping))
                .or_default()
                .push((order, initial, current));
        }
    }
    let mut first_pass = 0;
    let mut current_pass = 0;
    let mut validated = 0;
    let mut first_unknown = 0;
    let mut current_unknown = 0;
    let mut tasks: BTreeMap<String, CriterionStatus> = BTreeMap::new();
    for key in &members {
        let Some(payload) = payloads.get(key) else {
            first_unknown += 1;
            current_unknown += 1;
            continue;
        };
        let mut first_rows = Vec::new();
        let mut current_rows = Vec::new();
        for mapping in &payload.mappings {
            let mut entries = observations
                .get(&(key.clone(), mapping.clone()))
                .cloned()
                .unwrap_or_default();
            entries.sort_by_key(|entry| entry.0);
            let ambiguous = entries.len() > 1
                && (entries.iter().any(|entry| entry.0.is_none())
                    || entries.windows(2).any(|pair| pair[0].0 == pair[1].0));
            if let Some(first) = entries.first() {
                first_rows.push(CriterionRow {
                    mapping: mapping.clone(),
                    status: if ambiguous {
                        CriterionStatus::Unverified
                    } else {
                        first.1
                    },
                });
                current_rows.push(CriterionRow {
                    mapping: mapping.clone(),
                    status: if ambiguous {
                        CriterionStatus::Unverified
                    } else {
                        entries.last().unwrap().2
                    },
                });
            }
        }
        let first = super::criterion_status(&payload.mappings, &first_rows);
        let current = super::criterion_status(&payload.mappings, &current_rows);
        first_pass += u64::from(first == CriterionStatus::Pass);
        current_pass += u64::from(current == CriterionStatus::Pass);
        validated += u64::from(matches!(
            current,
            CriterionStatus::Pass | CriterionStatus::Fail
        ));
        first_unknown += u64::from(matches!(
            first,
            CriterionStatus::Unverified | CriterionStatus::Superseded
        ));
        current_unknown += u64::from(matches!(
            current,
            CriterionStatus::Unverified | CriterionStatus::Superseded
        ));
        for mapping in &payload.mappings {
            let state = tasks
                .entry(mapping.task_id.clone())
                .or_insert(CriterionStatus::Pass);
            *state = match (*state, current) {
                (CriterionStatus::Fail, _) | (_, CriterionStatus::Fail) => CriterionStatus::Fail,
                (CriterionStatus::Pass, CriterionStatus::Pass) => CriterionStatus::Pass,
                _ => CriterionStatus::Unverified,
            };
        }
    }
    for record in &records {
        if record.source_kind == "blocker"
            && !matches!(
                record.content["status"].as_str(),
                Some("resolved" | "closed")
            )
        {
            if let Some(task) = record
                .task_id
                .as_deref()
                .or_else(|| record.content["task_id"].as_str())
            {
                if let Some(converged) = tasks.get_mut(task) {
                    *converged = CriterionStatus::Fail;
                }
            }
        }
    }
    let denominator = complete.then_some(members.len() as u64);
    let mut first = input.metric_result("correctness-first-pass-v1", population, "ratio");
    first.set_ratio(first_pass, denominator, first_unknown);
    let mut current = input.metric_result("correctness-current-pass-v1", population, "ratio");
    current.set_ratio(current_pass, denominator, current_unknown);
    let mut coverage =
        input.metric_result("correctness-validation-coverage-v1", population, "ratio");
    coverage.set_ratio(validated, denominator, 0);
    let mut convergence =
        input.metric_result("correctness-task-convergence-v1", population, "tasks");
    convergence.set_ratio(
        tasks
            .values()
            .filter(|status| **status == CriterionStatus::Pass)
            .count() as u64,
        (complete && members.iter().all(|key| payloads.contains_key(key)))
            .then_some(tasks.len() as u64),
        tasks
            .values()
            .filter(|status| **status == CriterionStatus::Unverified)
            .count() as u64,
    );
    Ok(Correctness {
        first_pass: first,
        current_pass: current,
        validation_coverage: coverage,
        task_convergence: convergence,
    })
}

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
    pub missing_references: Vec<super::MissingReference>,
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

    fn criterion_population(
        &self,
        population: &str,
    ) -> Result<(BTreeSet<(String, String)>, bool), FreezeError> {
        let mut members = BTreeSet::new();
        let mut declared = BTreeSet::new();
        let mut has_manifest = false;
        for record in self.population_records(population) {
            match record.source_kind.as_str() {
                "criterion-membership" => {
                    let bindings: Vec<super::CriterionBinding> =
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
                        let payload: super::CriterionPayload =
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

    fn add_limitation(&mut self, reason: String) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::ObservationRecord;
    use dispatch::usage::*;
    use serde_json::{json, Value};

    #[test]
    fn correction_effectiveness_native_observation_joins_one_attempt() {
        let record = |kind: &str, event: &str, time, content: Value| {
            let record = EvidenceRecord {
                schema_version: 1,
                run_id: "run".into(),
                event_id: event.into(),
                operation_id: "sample".into(),
                task_id: Some("task".into()),
                phase: "test".into(),
                attempt_id: Some("sample".into()),
                parent_attempt_id: None,
                plan_generation: None,
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: time,
                content_hash: crate::usage::digest_bytes(content.to_string().as_bytes()),
                content,
            };
            let source = ScopedEvidence {
                scope: "run".into(),
                event_id: event.into(),
                digest: crate::usage::store::record_digest(&record).unwrap(),
                membership: EvidenceMembership::Run,
                association_basis: "run-scope".into(),
            };
            (source, record)
        };
        let binding = record(
            "phase-binding",
            "phase-binding-sample",
            1,
            json!({
                "expected_workdir_observation_version":1,
                "evidence_refs":[{"scope":"run","event_id":"workdir-observation-sample"}],
            }),
        );
        let receipt = record(
            "phase",
            "phase-sample",
            25,
            json!({
                "test_verdict":"PASS",
                "raw_content":"Verdict: PASS",
                "pipeline_evidence":{"schema_version":1,"executor_terminal_state":"completed","attempt_id":"sample","task_id":"task"},
            }),
        );
        let native = record(
            "workdir-observation",
            "workdir-observation-sample",
            20,
            json!({
                "status":"observed-change","native_terminal_state":"workdir-changed",
            }),
        );
        let tokens = |value| TokenMetric {
            count: Metric {
                value: Availability::Reported {
                    value: TokenCount::new(value).unwrap(),
                },
                semantics: CounterSemantics::Delta,
                descendants: DescendantScope::Own,
                window: Some(ObservationWindow::new(1, 20).unwrap()),
            },
            relation: CounterRelation::Exclusive,
        };
        let mut observation = UsageObservation::new();
        observation.identity.run_id = Some("run".into());
        observation.identity.attempt_id = Some("sample".into());
        observation.identity.task_id = Some("task".into());
        observation.identity.phase = Some("test".into());
        observation.identity.session_id = Some("session".into());
        observation.tokens = TokenUsage {
            input: tokens(0),
            output: tokens(17),
            cached_input: tokens(0),
            cache_write: tokens(0),
            reasoning: tokens(0),
            other: tokens(0),
        };
        let input = MetricInput {
            run_id: "run".into(),
            cutoff_unix_ms: 100,
            evidence: vec![binding, receipt.clone(), native.clone()],
            observations: vec![ObservationRecord {
                observation_id: "usage".into(),
                observation,
            }],
            intervals: Vec::new(),
            usage_evidence_ids: BTreeMap::new(),
            snapshot_ids: BTreeMap::new(),
            missing_references: Vec::new(),
        };
        let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
        assert_eq!(report.catalog.observed(), 1);
        assert_eq!(report.catalog.incidents.len(), 1);
        assert_eq!(report.catalog.incidents[0].incident_id(), "sample");
        let [attempt] = report.catalog.attempts() else {
            panic!("expected one attempt")
        };
        assert_eq!(attempt.outcome(), AttemptOutcome::Failed);
        assert_eq!(attempt.terminal_at_unix_ms(), Some(20));
        assert_eq!(attempt.native_terminal_state(), Some("workdir-changed"));
        assert_eq!(attempt.receipt_terminal_states(), ["completed"]);
        assert_eq!(attempt.observation_ids(), ["usage"]);
        assert!(attempt.sources().contains(&receipt.0));
        assert!(attempt.sources().contains(&native.0));
        assert_eq!(input.evidence[1].1.content["raw_content"], "Verdict: PASS");
        assert!(report
            .catalog
            .result()
            .limitations()
            .iter()
            .any(|reason| { reason == "native-receipt-terminal-conflict:run:sample:sample" }));
        let cost = cost_efficiency(&input, "actual").unwrap();
        assert_eq!(cost.tokens.total.numerator(), Some(17));
        assert_eq!(cost.tokens.failure.numerator(), Some(17));

        for field in ["scope", "operation", "task", "phase", "attempt", "cutoff"] {
            let mut mismatched = input.clone();
            let (source, record) = &mut mismatched.evidence[2];
            match field {
                "scope" => {
                    source.scope = "other".into();
                    record.run_id = "other".into();
                }
                "operation" => record.operation_id = "other".into(),
                "task" => record.task_id = Some("other".into()),
                "phase" => record.phase = "audit".into(),
                "attempt" => record.attempt_id = Some("other".into()),
                "cutoff" => record.recorded_at_unix_ms = input.cutoff_unix_ms + 1,
                _ => unreachable!(),
            }
            let catalog = incident_catalog(&mismatched, "actual").unwrap();
            assert_eq!(catalog.observed(), 0, "{field}");
            assert_eq!(catalog.attempts().len(), 1, "{field}");
            assert_eq!(
                catalog.attempts()[0].native_terminal_state(),
                None,
                "{field}"
            );
        }
        let mut unbound = input.clone();
        unbound.evidence = vec![native.clone()];
        unbound.observations.clear();
        assert!(incident_catalog(&unbound, "actual")
            .unwrap()
            .attempts()
            .is_empty());

        let mut conflict = input;
        let mut other = native;
        other.0.event_id = "other-observation".into();
        other.1.event_id = other.0.event_id.clone();
        other.1.content["native_terminal_state"] = json!("timeout");
        conflict.evidence.push(other);
        assert!(matches!(
            incident_catalog(&conflict, "actual"),
            Err(FreezeError::Integrity(_))
        ));
    }
}
