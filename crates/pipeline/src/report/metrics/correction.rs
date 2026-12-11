use super::*;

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

pub(super) fn correction_time(value: &serde_json::Value) -> Option<u64> {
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

pub(super) fn correction_rule_matches(left: &serde_json::Value, right: &serde_json::Value) -> bool {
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

pub(super) fn correction_reference_verified(
    input: &MetricInput,
    reference: &serde_json::Value,
) -> bool {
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

pub(super) fn correction_rule_verified(input: &MetricInput, record: &EvidenceRecord) -> bool {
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

pub(super) fn correction_resolve(catalog: &IncidentCatalog, id: &str) -> Option<IncidentReference> {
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
pub(super) struct RecurrenceProof<'a> {
    checker: &'a str,
    trigger: &'a str,
    occurred_at: u64,
    applied_at: u64,
    outcome: &'a str,
}

pub(super) fn recurrence_proofs<'a>(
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

pub(super) fn recurrence_proof<'a, 'b>(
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

pub(super) fn independent_recurrence_incident(incident: &FailureIncident) -> bool {
    !incident.ancestry_unresolved
        && incident.previous_incident.is_none()
        && incident.first_failure_unix_ms.is_some()
        && !incident
            .limitations
            .iter()
            .any(|reason| reason == "task-identity-unknown")
}

pub(super) fn correction_criterion_delta(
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
            if !crate::report::store::same_content(prior, record) {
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
