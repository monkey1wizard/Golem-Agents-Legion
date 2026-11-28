use pipeline::report::{aggregate_runs, MetricResult, MetricState};

fn correction_effectiveness_record(
    input: &mut pipeline::report::MetricInput,
    id: &str,
    incidents: &[&str],
    status: &str,
) {
    use serde_json::json;
    if !input
        .evidence
        .iter()
        .any(|(_, r)| r.event_id == "rule-proof")
    {
        recovery_record(
            input,
            "rule-proof",
            "rule-proof",
            "rule",
            (None, None, "correct"),
            1,
            json!({"rule":"Reject unsafe writes"}),
        );
    }
    let proof = input
        .evidence
        .iter()
        .find(|(_, r)| r.event_id == "rule-proof")
        .unwrap();
    let digest = pipeline::usage::store::record_digest(&proof.1).unwrap();
    input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.event_id == "rule-proof")
        .unwrap()
        .0
        .digest = digest.clone();
    recovery_record(
        input,
        &format!("correction-{id}"),
        id,
        "correction",
        (None, None, "correct"),
        50_000,
        json!({"schema_version":1,"correction_id":id,"revision":1,"incident_ids":incidents,
            "mechanism":{"mechanism_id":id,"path":"src/check.rs","level":"behavior-test","reason_for_level":"Checks runtime input"},
            "rule":{"rule_id":"safe-write","version":"1","effective_at":20_000,
                "evidence_refs":[{"evidence_id":"rule-proof","sha256":digest}]},
            "verification":{"status":status,"evidence_refs":[{"evidence_id":"rule-proof","sha256":digest}]},"register_sha256":"a".repeat(64)}),
    );
    input.evidence.last_mut().unwrap().0.membership = pipeline::report::EvidenceMembership::Context;
}

fn refresh_evidence(
    source: &mut pipeline::report::ScopedEvidence,
    record: &mut pipeline::report::EvidenceRecord,
) {
    record.content_hash = pipeline::usage::digest_bytes(record.content.to_string().as_bytes());
    source.digest = pipeline::usage::store::record_digest(record).unwrap();
}

fn frozen_correction_input(
    input: &mut pipeline::report::MetricInput,
) -> pipeline::report::MetricInput {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    let directory = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(directory.path()).unwrap();
    for (source, record) in &mut input.evidence {
        refresh_evidence(source, record);
        store.publish(record).unwrap();
    }
    let frozen = freeze_inputs(directory.path(), "run").unwrap();
    frozen.verify(directory.path()).unwrap();
    MetricInput::from_frozen(&frozen).unwrap()
}

fn control_recurrence_proof(
    input: &mut pipeline::report::MetricInput,
    original_id: &str,
    trigger: &str,
    applied_at: u64,
) {
    use serde_json::json;
    let (source, incident) = input
        .evidence
        .iter_mut()
        .find(|(_, record)| record.event_id == original_id)
        .unwrap();
    refresh_evidence(source, incident);
    let reference = json!({"scope":source.scope,"event_id":source.event_id,"sha256":source.digest});
    let occurred_at = incident.recorded_at_unix_ms;
    let correction = &input
        .evidence
        .iter()
        .find(|(_, record)| record.event_id == "correction-fix")
        .unwrap()
        .1
        .content;
    let id = format!("violation-{original_id}");
    let proof = json!({
        "population":"control",
        "checker_id":"workdir-rule-checker",
        "trigger_id":trigger,
        "outcome":"violation",
        "rule":correction["rule"],
        "occurred_at":occurred_at,
        "correction_id":correction["correction_id"],
        "correction_revision":correction["revision"],
        "applied_at":applied_at,
        "mechanism_sha256":pipeline::usage::digest_bytes(correction["mechanism"].to_string().as_bytes()),
        "evidence_refs":[reference],
    });
    recovery_record(
        input,
        &id,
        &id,
        "recurrence-proof",
        (None, None, "test"),
        49_000,
        proof,
    );
}

#[test]
fn correction_effectiveness_confirms_only_post_fix_with_prior_threshold_support() {
    use pipeline::report::{
        metrics::{correction_effectiveness, CorrectionScope},
        EvidenceMembership,
    };
    use serde_json::json;
    let mut input = recovery_input();
    recovery_attempt(&mut input, "prior", "prior", None, "failed", 25_000);
    input.evidence[0].0.membership = EvidenceMembership::Context;
    input.evidence[0].0.scope = "history".into();
    input.evidence[0].1.run_id = "history".into();
    recovery_attempt(&mut input, "current", "current", None, "failed", 30_000);
    correction_effectiveness_record(&mut input, "fix", &["prior", "current"], "pass");
    for (_, record) in &mut input.evidence {
        if record.event_id != "rule-proof" {
            record.content["population"] = json!("control");
        }
    }
    correction_effectiveness_record(&mut input, "actual-fix", &[], "pass");
    control_recurrence_proof(&mut input, "attempt-prior", "first-trigger", 27_000);
    control_recurrence_proof(&mut input, "attempt-current", "second-trigger", 27_000);
    let source_input = input.clone();
    let mut input = frozen_correction_input(&mut input);
    let original = input.evidence.clone();
    let report = correction_effectiveness(&input, "control", CorrectionScope::Run).unwrap();
    let correction = &report.corrections[0];
    assert_eq!(
        (
            correction.confirmed_count,
            correction.candidate_count,
            correction.threshold_met
        ),
        (1, 0, true)
    );
    assert_eq!(correction.confirmed[0].incident_id(), "current");
    assert_eq!(correction.canonical_incident_ids.len(), 2);
    assert_eq!(correction.recurrence.state(), MetricState::Complete);
    assert_eq!(correction.recurrence.denominator(), None);
    assert_eq!(correction.recurrence.value(), None);
    assert_eq!(correction.recurrence.bounds(), (None, None));
    assert!(correction
        .recurrence
        .limitations()
        .iter()
        .any(|s| s == "rule-opportunity-denominator-unavailable"));
    assert_eq!(input.evidence, original);
    input.evidence.reverse();
    assert_eq!(
        correction_effectiveness(&input, "control", CorrectionScope::Run).unwrap(),
        report
    );
    let actual = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(actual.corrections.len(), 1);
    assert_eq!(actual.corrections[0].confirmed_count, 0);
    assert!(actual.corrections[0].canonical_incident_ids.is_empty());
    assert!(actual.catalog.incidents().is_empty());
    assert!(actual.catalog.result().sources().iter().all(|source| {
        !matches!(
            source.event_id.as_str(),
            "attempt-prior" | "attempt-current"
        )
    }));

    let mut mixed = source_input.clone();
    recovery_attempt(&mut mixed, "extra", "extra", None, "failed", 42_000);
    mixed.evidence.last_mut().unwrap().1.content["population"] = json!("control");
    mixed
        .evidence
        .iter_mut()
        .find(|(_, record)| record.event_id == "correction-fix")
        .unwrap()
        .1
        .content["incident_ids"] = json!(["prior", "current", "extra", "missing"]);
    let mixed = frozen_correction_input(&mut mixed);
    let report = correction_effectiveness(&mixed, "control", CorrectionScope::Run).unwrap();
    let correction = &report.corrections[0];
    assert!(correction.threshold_met);
    assert_eq!(
        (correction.confirmed_count, correction.candidate_count),
        (1, 2)
    );
    assert_eq!(correction.confirmed[0].incident_id(), "current");
    assert_eq!(correction.recurrence.state(), MetricState::ObservedSubset);

    let mut after_prior = source_input;
    for (_, record) in &mut after_prior.evidence {
        if record.content["population"] == "control" && record.content.get("rule").is_some() {
            record.content["rule"]["effective_at"] = json!(26_000);
        }
    }
    let reactivated = frozen_correction_input(&mut after_prior);
    let report = correction_effectiveness(&reactivated, "control", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count,
            report.corrections[0].threshold_met
        ),
        (0, 1, false)
    );

    for (field, value) in [
        ("trigger_id", json!("first-trigger")),
        ("checker_id", json!("unrelated-checker")),
        ("outcome", json!("compliant")),
        ("applied_at", json!(23_000)),
        ("correction_revision", json!(2)),
        ("mechanism_sha256", json!("0".repeat(64))),
        (
            "evidence_refs",
            json!([{"scope":"run","event_id":"attempt-current","sha256":"0".repeat(64)}]),
        ),
    ] {
        let mut mismatched = input.clone();
        mismatched
            .evidence
            .iter_mut()
            .find(|(_, record)| record.event_id == "violation-attempt-current")
            .unwrap()
            .1
            .content[field] = value;
        let report =
            correction_effectiveness(&mismatched, "control", CorrectionScope::Run).unwrap();
        assert!(!report.corrections[0].threshold_met, "{field}");
        assert_eq!(report.corrections[0].confirmed_count, 0, "{field}");
        assert_eq!(report.corrections[0].candidate_count, 1, "{field}");
    }
}

#[test]
fn correction_effectiveness_single_incident_and_missing_rule_facts_remain_candidates() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "current", "current", None, "failed", 30_000);
    correction_effectiveness_record(&mut input, "fix", &["current"], "pass");
    for (_, record) in &mut input.evidence {
        record.content["population"] = serde_json::json!("control");
    }
    let report = correction_effectiveness(&input, "control", CorrectionScope::Run).unwrap();
    let correction = &report.corrections[0];
    assert_eq!(
        (
            correction.confirmed_count,
            correction.candidate_count,
            correction.threshold_met
        ),
        (0, 1, false)
    );
    assert_eq!(correction.recurrence.state(), MetricState::ObservedSubset);
    recovery_attempt(&mut input, "second", "second", None, "failed", 40_000);
    input.evidence.last_mut().unwrap().1.content["population"] = serde_json::json!("control");
    input
        .evidence
        .iter_mut()
        .find(|(_, record)| record.source_kind == "correction")
        .unwrap()
        .1
        .content["incident_ids"] = serde_json::json!(["current", "second"]);
    let report = correction_effectiveness(&input, "control", CorrectionScope::Run).unwrap();
    let correction = &report.corrections[0];
    assert_eq!(
        (
            correction.confirmed_count,
            correction.candidate_count,
            correction.threshold_met
        ),
        (0, 2, false)
    );
    assert_eq!(correction.recurrence.state(), MetricState::ObservedSubset);
    assert!(correction.candidates.iter().all(|candidate| {
        [
            "incident-violation-proof-unverified",
            "incident-independence-unconfirmed",
            "correction-application-unverified",
        ]
        .iter()
        .all(|reason| candidate.reasons.iter().any(|saved| saved == reason))
    }));
    for field in ["version", "effective_at", "evidence_refs"] {
        let mut missing = input.clone();
        let record = missing
            .evidence
            .iter_mut()
            .find(|(_, r)| r.source_kind == "correction")
            .unwrap();
        record.1.content["rule"][field] = serde_json::Value::Null;
        let report = correction_effectiveness(&missing, "control", CorrectionScope::Run).unwrap();
        assert_eq!(
            (
                report.corrections[0].confirmed_count,
                report.corrections[0].candidate_count
            ),
            (0, 2),
            "{field}"
        );
        assert_eq!(
            report.corrections[0].recurrence.state(),
            MetricState::ObservedSubset
        );
    }
}

#[test]
fn correction_effectiveness_deduplicates_retries_copies_and_resolves_canonical_ids() {
    use pipeline::report::{
        metrics::{correction_effectiveness, CorrectionScope},
        EvidenceMembership,
    };
    let mut input = recovery_input();
    recovery_attempt(&mut input, "one", "first", None, "failed", 30_000);
    recovery_attempt(&mut input, "one", "retry", Some("first"), "failed", 40_000);
    correction_effectiveness_record(
        &mut input,
        "fix",
        &["first", "attempt-first", "retry", "unresolvable"],
        "pass",
    );
    for (_, record) in &mut input.evidence {
        if record.event_id != "rule-proof" {
            record.content["population"] = serde_json::json!("control");
        }
    }
    let mut translation = input.evidence[0].clone();
    translation.0.scope = "translation".into();
    translation.0.membership = EvidenceMembership::Context;
    translation.1.run_id = "translation".into();
    refresh_evidence(&mut translation.0, &mut translation.1);
    input.evidence.last_mut().unwrap().1.content["evidence_refs"] = serde_json::json!([{
        "scope":"translation","event_id":"attempt-first","sha256":translation.0.digest,
    }]);
    input.evidence.push(translation);
    let mut input = frozen_correction_input(&mut input);
    let report = correction_effectiveness(&input, "control", CorrectionScope::Project).unwrap();
    let correction = &report.corrections[0];
    assert_eq!(correction.canonical_incident_ids.len(), 1);
    assert_eq!(correction.canonical_incident_ids[0].incident_id(), "first");
    assert_eq!(
        report.catalog.resolve("translation", "attempt-first"),
        Some(&correction.canonical_incident_ids[0])
    );
    assert_eq!(
        report.catalog.resolve("run", "retry"),
        Some(&correction.canonical_incident_ids[0])
    );
    assert_eq!(
        (correction.confirmed_count, correction.candidate_count),
        (0, 2)
    );
    let unresolved = correction
        .candidates
        .iter()
        .find(|candidate| candidate.reference == "unresolvable")
        .unwrap();
    assert!(unresolved.incident.is_none());
    assert_eq!(
        unresolved.reasons,
        ["incident-identity-unresolved-or-ambiguous"]
    );
    input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.source_kind == "correction")
        .unwrap()
        .1
        .content["incident_ids"] = serde_json::json!(["first", "retry", "attempt-first"]);
    let report = correction_effectiveness(&input, "control", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 1)
    );
}

#[test]
fn correction_effectiveness_ambiguous_and_unlinked_attempts_cannot_confirm_independence() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "one", "shared", None, "failed", 30_000);
    recovery_attempt(&mut input, "two", "shared", None, "failed", 40_000);
    input.evidence[1].0.event_id = "other-shared".into();
    input.evidence[1].1.event_id = "other-shared".into();
    correction_effectiveness_record(&mut input, "fix", &["shared"], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 1)
    );
    assert!(report.corrections[0].canonical_incident_ids.is_empty());
    let mut input = recovery_input();
    recovery_attempt(
        &mut input,
        "one",
        "first",
        Some("missing-parent"),
        "failed",
        30_000,
    );
    recovery_attempt(&mut input, "two", "second", None, "failed", 40_000);
    correction_effectiveness_record(&mut input, "fix", &["first", "second"], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert!(!report.corrections[0].threshold_met);
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 2)
    );
}

#[test]
fn correction_effectiveness_mechanism_rate_preserves_unknown_and_zero_denominator() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    for (id, status) in [
        ("first", "pass"),
        ("second", "pass"),
        ("missing", "not-run"),
    ] {
        correction_effectiveness_record(&mut input, id, &[], status);
    }
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    let rate = &report.mechanism_verification;
    assert_eq!(
        (rate.numerator(), rate.denominator(), rate.missing_count()),
        (Some(2), Some(3), 1)
    );
    assert_eq!(rate.state(), MetricState::Interval);
    assert_eq!(rate.value(), None);
    assert_eq!(rate.bounds(), (Some(2.0 / 3.0), Some(1.0)));
    for (_, record) in &mut input.evidence {
        if record.source_kind == "correction" {
            record.content["mechanism"] = serde_json::Value::Null;
        }
    }
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        report.mechanism_verification.state(),
        MetricState::NotApplicable
    );
    assert_eq!(report.mechanism_verification.denominator(), Some(0));
}

#[test]
fn correction_effectiveness_criterion_delta_uses_matching_specs_and_percentage_points() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    for (id, outcome) in [
        ("one", "pass"),
        ("two", "pass"),
        ("three", "fail"),
        ("four", "fail"),
    ] {
        security_criterion(&mut input, id, "actual", "orchestrator-check", outcome);
    }
    let mut rerun = input
        .evidence
        .iter()
        .find(|(_, r)| r.event_id == "three-result")
        .unwrap()
        .clone();
    rerun.0.event_id = "three-rerun".into();
    rerun.1.event_id = "three-rerun".into();
    rerun.1.recorded_at_unix_ms = 30_000;
    rerun.1.content["result_sequence"] = serde_json::json!(2);
    rerun.1.content["status"] = serde_json::json!("pass");
    rerun.1.content["criterion_results"][0]["outcome"] = serde_json::json!("pass");
    input.evidence.push(rerun);
    correction_effectiveness_record(&mut input, "fix", &[], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    let delta = &report.corrections[0].criterion_delta;
    assert_eq!(
        (delta.pre.numerator(), delta.pre.denominator()),
        (Some(2), Some(4))
    );
    assert_eq!(
        (delta.post.numerator(), delta.post.denominator()),
        (Some(3), Some(4))
    );
    assert_eq!(delta.result.value(), Some(25.0));
    assert_eq!(delta.result.unit(), "percentage-points");
    assert_eq!(delta.result.state(), MetricState::Complete);
    let mut payload = criterion_payload("four");
    payload.declaration.pass_condition = "Changed acceptance specification".into();
    let before = input.evidence.len();
    security_criterion_payload(&mut input, "four", "actual", "test", "pass", payload);
    for (source, record) in &mut input.evidence[before..] {
        record.recorded_at_unix_ms = 40_000;
        record.event_id.push_str("-changed");
        source.event_id = record.event_id.clone();
    }
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    let delta = &report.corrections[0].criterion_delta.result;
    assert_eq!(
        (delta.state(), delta.value()),
        (MetricState::Unavailable, None)
    );
    assert!(delta.limitations().iter().any(|s| s == "not-comparable"));
}

#[test]
fn correction_effectiveness_zero_incidents_has_observation_wording_and_unknown_opportunities() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "prior", "prior", None, "failed", 10_000);
    correction_effectiveness_record(&mut input, "fix", &["prior"], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    let correction = &report.corrections[0];
    assert_eq!(
        (correction.confirmed_count, correction.candidate_count),
        (0, 0)
    );
    assert_eq!(correction.recurrence.state(), MetricState::Complete);
    assert_eq!(correction.recurrence.denominator(), None);
    assert_eq!(correction.recurrence.coverage().expected(), None);
    assert_eq!(
        correction.recurrence_description(),
        "Recurrence not yet observed."
    );
    assert_eq!(correction.criterion_delta.result.value(), None);
    input
        .missing_references
        .push(pipeline::report::MissingReference {
            source_scope: "run".into(),
            source_id: "correction-fix".into(),
            reference: "missing".into(),
            reason: "evidence-unavailable".into(),
            remedy: "Preserve the missing event and freeze again".into(),
        });
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        report.corrections[0].recurrence.state(),
        MetricState::ObservedSubset
    );
    assert_eq!(
        report.corrections[0].recurrence_description(),
        "Recurrence evidence is incomplete."
    );
    assert_eq!(report.corrections[0].recurrence.missing_count(), 1);
}

#[test]
fn correction_effectiveness_project_scope_cutoff_and_populations_stay_separate() {
    use pipeline::report::{
        metrics::{correction_effectiveness, CorrectionScope},
        EvidenceMembership,
    };
    let mut input = recovery_input();
    for (id, time) in [("first", 30_000), ("second", 40_000)] {
        recovery_attempt(&mut input, id, id, None, "failed", time);
        let saved = input.evidence.last_mut().unwrap();
        saved.0.membership = EvidenceMembership::Context;
        saved.0.scope = "history".into();
        saved.1.run_id = "history".into();
    }
    correction_effectiveness_record(&mut input, "fix", &["first", "second"], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(report.corrections[0].confirmed_count, 0);
    assert_eq!(report.corrections[0].candidate_count, 0);
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Project).unwrap();
    assert_eq!(report.corrections[0].confirmed_count, 0);
    assert_eq!(report.corrections[0].candidate_count, 2);
    assert_eq!(report.corrections[0].recurrence.scope(), "project");
    assert_eq!(report.catalog.observed(), 0);
    assert_eq!(report.catalog.context_count(), 2);
    assert!(
        correction_effectiveness(&input, "control", CorrectionScope::Project)
            .unwrap()
            .corrections
            .is_empty()
    );
    let original = input.evidence.len();
    correction_effectiveness_record(&mut input, "future", &["first", "second"], "pass");
    for (_, r) in &mut input.evidence[original..] {
        r.recorded_at_unix_ms = input.cutoff_unix_ms + 1;
    }
    assert_eq!(
        correction_effectiveness(&input, "actual", CorrectionScope::Project)
            .unwrap()
            .corrections
            .len(),
        1
    );
}

#[test]
fn correction_effectiveness_replays_frozen_inputs_without_storage() {
    use pipeline::report::{
        freeze_inputs,
        metrics::{correction_effectiveness, CorrectionScope},
        EvidenceStore, MetricInput,
    };
    let mut input = recovery_input();
    recovery_attempt(&mut input, "first", "first", None, "failed", 10_000);
    recovery_attempt(&mut input, "second", "second", None, "failed", 30_000);
    correction_effectiveness_record(&mut input, "fix", &["first", "second"], "pass");
    let directory = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(directory.path()).unwrap();
    for (_, record) in &input.evidence {
        store.publish(record).unwrap();
    }
    let frozen = freeze_inputs(directory.path(), "run").unwrap();
    frozen.verify(directory.path()).unwrap();
    let replay = MetricInput::from_frozen(&frozen).unwrap();
    drop(store);
    directory.close().unwrap();
    let report = correction_effectiveness(&replay, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 1)
    );
}

#[test]
fn correction_effectiveness_rule_identity_provenance_and_unnamed_causes_stay_unconfirmed() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "first", "first", None, "failed", 30_000);
    recovery_attempt(&mut input, "second", "second", None, "failed", 40_000);
    correction_effectiveness_record(&mut input, "fix", &["first"], "pass");
    correction_effectiveness_record(&mut input, "other-version", &["second"], "pass");
    input.evidence.last_mut().unwrap().1.content["rule"]["version"] = serde_json::json!("2");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert!(report
        .corrections
        .iter()
        .all(|c| !c.threshold_met && c.candidate_count == 1));
    input.evidence.last_mut().unwrap().1.content["rule"]["version"] = serde_json::json!("1");
    input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.event_id == "correction-fix")
        .unwrap()
        .1
        .content["rule"]["evidence_refs"][0]["sha256"] = serde_json::json!("0".repeat(64));
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert!(report
        .corrections
        .iter()
        .all(|c| !c.threshold_met && c.confirmed_count == 0));
    input
        .evidence
        .retain(|(_, r)| r.event_id != "correction-other-version");
    input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.event_id == "attempt-second")
        .unwrap()
        .1
        .content["rule_id"] = serde_json::json!("safe-write");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 2)
    );
    assert!(report.corrections[0].candidates.iter().all(|c| c
        .reasons
        .iter()
        .any(|s| s == "effective-rule-or-provenance-unconfirmed")));
}

#[test]
fn correction_effectiveness_latest_revision_counts_mechanism_once_and_failure_is_known() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    correction_effectiveness_record(&mut input, "fix", &[], "pass");
    let mut revision = input.evidence.last().unwrap().clone();
    revision.0.event_id = "correction-fix-revised".into();
    revision.1.event_id = revision.0.event_id.clone();
    revision.1.content["revision"] = serde_json::json!(2);
    revision.1.content["verification"]["status"] = serde_json::json!("fail");
    input.evidence.push(revision.clone());
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(report.corrections.len(), 1);
    assert_eq!(report.corrections[0].revision, 2);
    assert_eq!(
        (
            report.mechanism_verification.numerator(),
            report.mechanism_verification.denominator(),
            report.mechanism_verification.missing_count()
        ),
        (Some(0), Some(1), 0)
    );
    assert_eq!(report.mechanism_verification.value(), Some(0.0));
    revision.0.scope = "copy".into();
    revision.1.run_id = "copy".into();
    input.evidence.push(revision);
    let copied = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(copied.corrections[0].sources.len(), 2);
    assert_eq!(copied.mechanism_verification.denominator(), Some(1));
    input.evidence.last_mut().unwrap().1.content["verification"]["status"] =
        serde_json::json!("pass");
    assert!(correction_effectiveness(&input, "actual", CorrectionScope::Run).is_err());
}

#[test]
fn correction_effectiveness_effective_time_accepts_saved_formats_and_cutoff_is_exclusive_of_future()
{
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "prior", "prior", None, "failed", 19_999);
    recovery_attempt(&mut input, "current", "current", None, "failed", 20_000);
    correction_effectiveness_record(&mut input, "fix", &["prior", "current"], "pass");
    for time in [
        serde_json::json!(20_000),
        serde_json::json!("1970-01-01T00:00:20Z"),
        serde_json::json!("1970-01-01T01:00:20+01:00"),
    ] {
        input.evidence.last_mut().unwrap().1.content["rule"]["effective_at"] = time;
        let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
        assert_eq!(report.corrections[0].confirmed_count, 0);
        assert_eq!(report.corrections[0].candidate_count, 1);
    }
    input.evidence.last_mut().unwrap().1.content["rule"]["effective_at"] =
        serde_json::json!("1970-01-01T00:00:19.999000001Z");
    assert_eq!(
        correction_effectiveness(&input, "actual", CorrectionScope::Run)
            .unwrap()
            .corrections[0]
            .candidate_count,
        1
    );
    input.evidence.last_mut().unwrap().1.content["rule"]["effective_at"] =
        serde_json::json!("1970-02-30T00:00:20Z");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 2)
    );
    input.evidence.last_mut().unwrap().1.content["rule"]["effective_at"] =
        serde_json::json!(20_000);
    let future_time = input.cutoff_unix_ms + 1;
    recovery_attempt(&mut input, "future", "future", None, "failed", future_time);
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(report.catalog.incidents().len(), 2);
    assert_eq!(report.corrections[0].candidate_count, 1);
}

#[test]
fn correction_effectiveness_project_unknown_history_does_not_prove_zero_recurrence() {
    use pipeline::report::{
        metrics::{correction_effectiveness, CorrectionScope},
        EvidenceMembership,
    };
    let mut input = recovery_input();
    recovery_attempt(&mut input, "history", "history", None, "unknown", 30_000);
    input.evidence[0].0.membership = EvidenceMembership::Context;
    input.evidence[0].0.scope = "history".into();
    input.evidence[0].1.run_id = "history".into();
    correction_effectiveness_record(&mut input, "fix", &[], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Project).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 0)
    );
    assert_eq!(
        report.corrections[0].recurrence.state(),
        MetricState::ObservedSubset
    );
    assert_eq!(report.corrections[0].recurrence.missing_count(), 1);
    assert_eq!(
        report.corrections[0].recurrence_description(),
        "Recurrence evidence is incomplete."
    );
}

#[test]
fn correction_effectiveness_retry_after_fix_retains_the_prior_incident_time() {
    use pipeline::report::metrics::{correction_effectiveness, CorrectionScope};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "one", "prior", None, "failed", 10_000);
    recovery_attempt(&mut input, "one", "retry", Some("prior"), "failed", 30_000);
    recovery_attempt(&mut input, "two", "current", None, "failed", 40_000);
    correction_effectiveness_record(&mut input, "fix", &["retry", "current"], "pass");
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap();
    assert_eq!(
        (
            report.corrections[0].confirmed_count,
            report.corrections[0].candidate_count
        ),
        (0, 1)
    );
    assert_eq!(report.corrections[0].candidates[0].reference, "current");
    assert_eq!(
        report.corrections[0].canonical_incident_ids[0].incident_id(),
        "prior"
    );
}

fn cost_observation(
    attempt: &str,
    task: &str,
    tokens: u64,
    start: u64,
    end: u64,
) -> pipeline::usage::ObservationRecord {
    use dispatch::usage::*;
    let mut observation = UsageObservation::new();
    observation.identity = ObservationIdentity {
        run_id: Some("run".into()),
        task_id: Some(task.into()),
        attempt_id: Some(attempt.into()),
        phase: Some("test".into()),
        session_id: Some(attempt.into()),
        ..Default::default()
    };
    observation.models.observed = Some("observed-model".into());
    let metric = |value| TokenMetric {
        count: Metric {
            value: Availability::Reported {
                value: TokenCount::new(value).unwrap(),
            },
            semantics: CounterSemantics::Delta,
            descendants: DescendantScope::Own,
            window: Some(ObservationWindow::new(start, end).unwrap()),
        },
        relation: CounterRelation::Exclusive,
    };
    observation.tokens = TokenUsage {
        input: metric(0),
        output: metric(tokens),
        cached_input: metric(0),
        cache_write: metric(0),
        reasoning: metric(0),
        other: metric(0),
    };
    observation.cost = Metric {
        value: Availability::Reported {
            value: MoneyAmount {
                amount: rust_decimal::Decimal::from(tokens)
                    * "0.015".parse::<rust_decimal::Decimal>().unwrap(),
                unit: MoneyUnit::Currency(CurrencyCode::new("USD").unwrap()),
                kind: MoneyKind::ProviderReported,
            },
        },
        semantics: CounterSemantics::Delta,
        descendants: DescendantScope::Own,
        window: Some(ObservationWindow::new(start, end).unwrap()),
    };
    pipeline::usage::ObservationRecord {
        observation_id: format!("obs-{attempt}"),
        observation,
    }
}

fn cost_attempt(
    input: &mut pipeline::report::MetricInput,
    task: &str,
    attempt: &str,
    parent: Option<&str>,
    pass: bool,
    tokens: u64,
    interval: (u64, u64),
) {
    use serde_json::json;
    recovery_phase(
        input,
        task,
        attempt,
        ("test", u64::from(parent.is_some()), None),
        pass,
        false,
        interval.1,
    );
    input.evidence.last_mut().unwrap().1.parent_attempt_id = parent.map(str::to_owned);
    recovery_record(
        input,
        &format!("expected-{attempt}"),
        attempt,
        "attempt-expected",
        (Some(task), Some(attempt), "test"),
        interval.0,
        json!({"status":"expected"}),
    );
    recovery_record(
        input,
        &format!("usage-{attempt}"),
        attempt,
        "attempt-usage",
        (Some(task), Some(attempt), "test"),
        interval.1,
        json!({"completeness":"complete","role":{"value":"golem-tester"}}),
    );
    input.observations.push(cost_observation(
        attempt, task, tokens, interval.0, interval.1,
    ));
    input.intervals.push(pipeline::usage::ElapsedInterval {
        attempt_id: attempt.into(),
        start_unix_ms: interval.0,
        end_unix_ms: interval.1,
        clock: pipeline::usage::ClockDomain::Controller,
    });
}

fn cost_input() -> pipeline::report::MetricInput {
    let mut input = recovery_input();
    cost_attempt(
        &mut input,
        "alpha",
        "alpha-fail",
        None,
        false,
        100,
        (0, 60_000),
    );
    cost_attempt(
        &mut input,
        "alpha",
        "alpha-retry",
        Some("alpha-fail"),
        true,
        30,
        (60_000, 120_000),
    );
    cost_attempt(&mut input, "beta", "beta-once", None, true, 30, (0, 60_000));
    security_criterion(&mut input, "alpha", "actual", "orchestrator-check", "pass");
    security_criterion(&mut input, "beta", "actual", "owner-acceptance", "accepted");
    input
}

fn cost_money(
    result: &pipeline::report::CostEfficiency,
    basis: pipeline::report::MoneyBasis,
) -> &pipeline::report::CostMeasure {
    &result
        .money
        .iter()
        .find(|m| m.basis == basis)
        .unwrap()
        .costs
}

#[test]
fn cost_efficiency_prices_only_reconciled_parent_quantities_and_subset_deltas() {
    use dispatch::usage::*;
    use pipeline::report::{
        cost_efficiency, cost_efficiency_with_inputs, CostAccountingInputs, MoneyBasis,
    };
    let mut input = recovery_input();
    cost_attempt(&mut input, "task", "parent", None, true, 80, (0, 60_000));
    cost_attempt(&mut input, "task", "child", None, true, 40, (0, 60_000));
    input.observations[1].observation.identity.parent_session_id = Some("parent".into());
    for (index, input_tokens, cached, reasoning) in [(0, 100, 20, 10), (1, 50, 10, 5)] {
        let tokens = &mut input.observations[index].observation.tokens;
        tokens.input.count.value = Availability::Reported {
            value: TokenCount::new(input_tokens).unwrap(),
        };
        tokens.cached_input.count.value = Availability::Reported {
            value: TokenCount::new(cached).unwrap(),
        };
        tokens.reasoning.count.value = Availability::Reported {
            value: TokenCount::new(reasoning).unwrap(),
        };
        tokens.cached_input.relation = CounterRelation::SubsetOf {
            category: UsageCategory::Input,
        };
        tokens.reasoning.relation = CounterRelation::SubsetOf {
            category: UsageCategory::Output,
        };
        if index == 0 {
            for metric in [
                &mut tokens.input,
                &mut tokens.output,
                &mut tokens.cached_input,
                &mut tokens.reasoning,
            ] {
                metric.count.descendants = DescendantScope::IncludesDescendants;
            }
        }
    }
    let rate_bytes = serde_json::to_vec(&serde_json::json!({"schema_version":1,"rate_set_id":"saved-subset-rates","rates":[
        {"provider":"provider","model":"observed-model","billing_mode":"api","category":"input","unit":"per_token","price":"0.02","money_unit":{"currency":"USD"}},
        {"provider":"provider","model":"observed-model","billing_mode":"api","category":"cached_input","unit":"per_token","price":"0.01","money_unit":{"currency":"USD"}},
        {"provider":"provider","model":"observed-model","billing_mode":"api","category":"output","unit":"per_token","price":"0.01","money_unit":{"currency":"USD"}},
        {"provider":"provider","model":"observed-model","billing_mode":"api","category":"reasoning","unit":"per_token","price":"0.03","money_unit":{"currency":"USD"}}
    ]})).unwrap();
    let rates = pipeline::usage::pricing::RateSet::parse(&rate_bytes).unwrap();
    let base = cost_efficiency(&input, "actual").unwrap();
    let snapshot = base
        .reconciliation
        .snapshot("fixed-parent", Some(rates.digest().into()));
    let pricing: Vec<_> = input
        .observations
        .iter()
        .map(|o| pipeline::usage::pricing::PricingInput {
            observation_id: o.observation_id.clone(),
            observation: o.observation.clone(),
            provider: "provider".into(),
            billing_mode: "api".into(),
        })
        .collect();
    let result = cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&snapshot),
            rates: Some(&rates),
            pricing_inputs: &pricing,
            assessment: None,
        },
    )
    .unwrap();
    assert_eq!(result.tokens.total.numerator(), Some(180));
    assert_eq!(
        cost_money(&result, MoneyBasis::RateEstimate)
            .total
            .decimal_total(),
        Some("2.80".parse().unwrap())
    );
    let mut cumulative = recovery_input();
    cost_attempt(
        &mut cumulative,
        "task",
        "series",
        None,
        true,
        80,
        (0, 60_000),
    );
    let mut baseline = cumulative.observations[0].clone();
    baseline.observation_id = "baseline".into();
    for record in [&mut baseline, &mut cumulative.observations[0]] {
        let end = if record.observation_id == "baseline" {
            10_000
        } else {
            60_000
        };
        let tokens = &mut record.observation.tokens;
        tokens.output.count.value = Availability::Reported {
            value: TokenCount::new(if end == 10_000 { 50 } else { 80 }).unwrap(),
        };
        tokens.cached_input.count.value = Availability::Reported {
            value: TokenCount::new(if end == 10_000 { 10 } else { 20 }).unwrap(),
        };
        tokens.input.count.value = Availability::Reported {
            value: TokenCount::new(if end == 10_000 { 50 } else { 100 }).unwrap(),
        };
        tokens.cached_input.relation = CounterRelation::SubsetOf {
            category: UsageCategory::Input,
        };
        for metric in [
            &mut tokens.input,
            &mut tokens.output,
            &mut tokens.cached_input,
            &mut tokens.cache_write,
            &mut tokens.reasoning,
            &mut tokens.other,
        ] {
            metric.count.semantics = CounterSemantics::CumulativeSnapshot;
            metric.count.window = Some(ObservationWindow::new(0, end).unwrap());
        }
    }
    cumulative.observations.push(baseline.clone());
    cumulative.observations.push(baseline);
    let delta = cost_efficiency(&cumulative, "actual").unwrap();
    assert_eq!(delta.tokens.total.numerator(), Some(80));
    assert_eq!(delta.cache_share.numerator(), Some(10));
    assert_eq!(delta.cache_share.denominator(), Some(50));
}

#[test]
fn cost_efficiency_preserves_unknown_outcomes_partial_counters_and_overlapping_retry_failures() {
    use dispatch::usage::*;
    use pipeline::report::cost_efficiency;
    let mut input = cost_input();
    let retry = input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.event_id == "phase-alpha-retry")
        .unwrap();
    retry.1.content["test_verdict"] = serde_json::json!("FAIL");
    let result = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(result.tokens.failure.numerator(), Some(130));
    assert_eq!(result.tokens.retry.numerator(), Some(30));
    assert_eq!(result.tokens.failure_share.value(), Some(130.0 / 160.0));
    assert_eq!(result.tokens.retry_share.value(), Some(30.0 / 160.0));
    input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.event_id == "phase-alpha-retry")
        .unwrap()
        .1
        .content
        .as_object_mut()
        .unwrap()
        .remove("test_verdict");
    let unknown = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(unknown.tokens.total.numerator(), Some(160));
    assert_eq!(unknown.tokens.failure.numerator(), Some(100));
    assert_eq!(unknown.tokens.failure_share.value(), None);
    assert_eq!(unknown.tokens.failure_share.state(), MetricState::Interval);
    assert_eq!(
        unknown.tokens.failure_share.bounds(),
        (Some(100.0 / 160.0), Some(130.0 / 160.0))
    );
    assert_eq!(unknown.tokens.retry.numerator(), Some(30));
    input.observations[2].observation.tokens.output.count.value = Availability::Partial {
        value: TokenCount::new(30).unwrap(),
        reason: "missing step tokens".into(),
    };
    let partial = cost_efficiency(&input, "actual").unwrap();
    assert_ne!(partial.tokens.total.state(), MetricState::Complete);
    assert_eq!(partial.tokens.total.decimal_lower_bound(), Some(130.into()));
    input.observations[0]
        .observation
        .tokens
        .cached_input
        .relation = CounterRelation::Unknown;
    assert_ne!(
        cost_efficiency(&input, "actual")
            .unwrap()
            .cache_share
            .state(),
        MetricState::Complete
    );
}

#[test]
fn cost_efficiency_keeps_control_context_and_main_session_attribution_distinct() {
    use pipeline::report::{cost_efficiency, EvidenceMembership};
    let mut input = cost_input();
    cost_attempt(
        &mut input,
        "control",
        "control-attempt",
        None,
        false,
        400,
        (0, 40_000),
    );
    for (_, r) in input
        .evidence
        .iter_mut()
        .filter(|(_, r)| r.task_id.as_deref() == Some("control"))
    {
        r.content["population"] = serde_json::json!("control");
    }
    let mut historical = cost_observation("historical", "historical", 500, 0, 40_000);
    historical.observation.identity.run_id = Some("previous-run".into());
    input.observations.push(historical);
    recovery_attempt(
        &mut input,
        "historical",
        "historical",
        None,
        "failed",
        40_000,
    );
    input.evidence.last_mut().unwrap().0.membership = EvidenceMembership::Context;
    input.evidence.last_mut().unwrap().0.scope = "previous-run".into();
    input.evidence.last_mut().unwrap().1.run_id = "previous-run".into();
    input.intervals.push(pipeline::usage::ElapsedInterval {
        attempt_id: "historical".into(),
        start_unix_ms: 0,
        end_unix_ms: 180_000,
        clock: pipeline::usage::ClockDomain::Controller,
    });
    assert_eq!(
        cost_efficiency(&input, "actual")
            .unwrap()
            .tokens
            .total
            .numerator(),
        Some(160)
    );
    let control = cost_efficiency(&input, "control").unwrap();
    assert_eq!(control.tokens.total.numerator(), Some(400));
    assert_eq!(control.tokens.failure.numerator(), Some(400));
    let mut main = cost_observation("main-session", "orchestrator", 10, 0, 120_000);
    main.observation.identity.attempt_id = None;
    main.observation.identity.task_id = None;
    input.observations.push(main);
    input.intervals.push(pipeline::usage::ElapsedInterval {
        attempt_id: "main-session".into(),
        start_unix_ms: 0,
        end_unix_ms: 150_000,
        clock: pipeline::usage::ClockDomain::Controller,
    });
    let with_main = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(with_main.tokens.total.numerator(), Some(170));
    assert_eq!(with_main.elapsed_ms.numerator(), Some(150_000));
    assert_eq!(with_main.active_ms.total.numerator(), Some(150_000));
    assert_eq!(with_main.role_ms.total.numerator(), Some(330_000));
    assert_eq!(
        with_main.role_times_ms["unknown"].numerator(),
        Some(150_000)
    );
    assert_eq!(
        with_main.phase_times_ms["unknown"].numerator(),
        Some(150_000)
    );
    assert_eq!(with_main.role_ms.failure.numerator(), Some(60_000));
    assert_eq!(with_main.role_ms.retry.numerator(), Some(60_000));
    assert_eq!(
        with_main.role_ms.failure_share.state(),
        MetricState::Interval
    );
    assert_eq!(with_main.role_ms.failure_share.value(), None);
    assert_eq!(with_main.active_ms.retry_share.value(), None);
    assert_eq!(with_main.intervention.numerator(), None);
    assert_eq!(with_main.owner_wait_ms, None);
    assert!(with_main
        .result
        .limitations()
        .iter()
        .any(|reason| { reason == "interval-attribution-unknown:main-session" }));
    assert_eq!(
        with_main.tokens.retry_share.state(),
        MetricState::ObservedSubset
    );
    assert_eq!(
        with_main.tokens.failure_share.state(),
        MetricState::Interval
    );
}

#[test]
fn cost_efficiency_uses_fixed_assessment_and_rejects_snapshot_or_rate_mismatches() {
    use pipeline::report::{cost_efficiency, cost_efficiency_with_inputs, CostAccountingInputs};
    let input = cost_input();
    let base = cost_efficiency(&input, "actual").unwrap();
    let snapshot = base.reconciliation.snapshot("fixed", None);
    let judgment = pipeline::usage::assessment::AssessmentRecord {
        schema_version: 1,
        assessment_id: "saved-judgment".into(),
        run_id: "run".into(),
        snapshot_id: "fixed".into(),
        snapshot_digest: pipeline::usage::digest_bytes(&serde_json::to_vec(&snapshot).unwrap()),
        useful_work_rule: "Keep verified work".into(),
        author: "owner".into(),
        session_id: "saved-owner-session".into(),
        model: "observed-model".into(),
        recorded_at_unix_ms: 130_000,
        supersedes: None,
        assignments: Vec::new(),
        residuals: Vec::new(),
    };
    let result = cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&snapshot),
            assessment: Some(&judgment),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.assessment.unwrap().assessment_id, "saved-judgment");
    let mut bad_snapshot = snapshot.clone();
    bad_snapshot.observations[0].digest = "different".into();
    assert!(cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&bad_snapshot),
            ..Default::default()
        }
    )
    .is_err());
    let rates = pipeline::usage::pricing::RateSet::parse(
        br#"{"schema_version":1,"rate_set_id":"empty","rates":[]}"#,
    )
    .unwrap();
    let pricing: Vec<_> = input
        .observations
        .iter()
        .map(|o| pipeline::usage::pricing::PricingInput {
            observation_id: o.observation_id.clone(),
            provider: "provider".into(),
            billing_mode: "api".into(),
            observation: o.observation.clone(),
        })
        .collect();
    let missing = cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&snapshot),
            rates: Some(&rates),
            pricing_inputs: &pricing,
            assessment: None,
        },
    )
    .unwrap();
    assert_eq!(
        cost_money(&missing, pipeline::report::MoneyBasis::RateEstimate)
            .total
            .state(),
        MetricState::Unavailable
    );
    assert_eq!(missing.rate_set_digest.as_deref(), Some(rates.digest()));
    assert!(missing
        .result
        .limitations()
        .iter()
        .any(|r| r.contains("no rate for output")));
    bad_snapshot = snapshot;
    bad_snapshot.rate_set_digest = Some("other-digest".into());
    assert!(cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&bad_snapshot),
            rates: Some(&rates),
            pricing_inputs: &pricing,
            assessment: None
        }
    )
    .is_err());
}

#[test]
fn cost_efficiency_keeps_elapsed_range_operation_union_and_monotonic_durations_separate() {
    use pipeline::report::cost_efficiency;
    use serde_json::json;
    let mut input = cost_input();
    for (id, phase, begin, end, duration) in [
        ("pipeline", "pipeline", 0, 180_000, 180_000),
        ("planning", "planning", 5000, 20_000, 10_000),
        ("collect", "collect", 0, 15_000, 15_000),
        ("finalize", "finalize", 170_000, 180_000, 10_000),
    ] {
        recovery_record(
            &mut input,
            &format!("{id}-start"),
            id,
            "operation-begin",
            (None, None, phase),
            begin,
            json!({"sequence":1}),
        );
        recovery_record(
            &mut input,
            &format!("{id}-end"),
            id,
            "operation-end",
            (None, None, phase),
            end,
            json!({"duration_ms":duration,"status":"completed"}),
        );
    }
    let result = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(result.elapsed_ms.numerator(), Some(180_000));
    assert_eq!(result.elapsed_per_task_ms.value(), Some(90_000.0));
    assert_eq!(result.active_ms.total.numerator(), Some(120_000));
    assert_eq!(result.role_ms.total.numerator(), Some(180_000));
    assert_eq!(result.operation_active_ms.numerator(), Some(180_000));
    assert_eq!(
        result.operation_phase_ms["planning"].numerator(),
        Some(10_000)
    );
    assert_eq!(
        result.operation_phase_ms["collect"].numerator(),
        Some(15_000)
    );
    assert!(result
        .result
        .limitations()
        .iter()
        .any(|r| r.contains("operation-clock-drift-monotonic-preferred:planning")));
    assert_eq!(result.throughput_per_hour.value(), Some(40.0));
    assert_eq!(result.owner_wait_ms, None);
}

#[test]
fn cost_efficiency_preserves_unit_costs_overlapping_slices_and_unsupported_owner_facts() {
    use pipeline::report::{
        cost_efficiency, cost_efficiency_with_inputs, CostAccountingInputs, MoneyBasis,
    };
    use rust_decimal::Decimal;
    let mut input = cost_input();
    recovery_record(
        &mut input,
        "handback",
        "handback",
        "handback",
        (None, None, "owner-acceptance"),
        130_000,
        serde_json::json!({"status":"pending","disposition":"assisted","owner_wait_ms":9000}),
    );
    let snapshot = cost_efficiency(&input, "actual")
        .unwrap()
        .reconciliation
        .snapshot("saved-unpriced", Some("saved-rate-digest".into()));
    let accounting = CostAccountingInputs {
        snapshot: Some(&snapshot),
        ..Default::default()
    };
    let result = cost_efficiency_with_inputs(&input, "actual", &accounting).unwrap();
    assert_eq!(result.result.state(), MetricState::Complete);
    assert_eq!(result.accepted_tasks.numerator(), Some(2));
    assert_eq!(result.tokens.total.numerator(), Some(160));
    assert_eq!(result.tokens.per_task.value(), Some(80.0));
    assert_eq!(result.tokens.failure_share.numerator(), Some(100));
    assert_eq!(result.tokens.failure_share.denominator(), Some(160));
    assert_eq!(result.tokens.retry_share.numerator(), Some(30));
    assert_eq!(result.tokens.failure_share.value(), Some(100.0 / 160.0));
    assert_eq!(result.tokens.retry_share.value(), Some(30.0 / 160.0));
    let provider = cost_money(&result, MoneyBasis::Provider);
    assert_eq!(
        provider.total.decimal_total(),
        Some("2.40".parse().unwrap())
    );
    assert_eq!(
        provider.per_task.decimal_total(),
        Some("1.20".parse().unwrap())
    );
    assert_eq!(result.elapsed_ms.numerator(), Some(120_000));
    assert_eq!(result.active_ms.total.numerator(), Some(120_000));
    assert_eq!(result.active_ms.per_task.value(), Some(60_000.0));
    assert_eq!(result.role_ms.total.numerator(), Some(180_000));
    assert_eq!(result.role_ms.retry.numerator(), Some(60_000));
    assert_eq!(result.throughput_per_hour.value(), Some(60.0));
    assert_eq!(result.intervention.state(), MetricState::Unavailable);
    assert_eq!(result.intervention.numerator(), None);
    assert_eq!(result.owner_wait_ms, None);
    assert!(result
        .intervention
        .limitations()
        .iter()
        .any(|r| r.contains("source-unavailable")));
    assert_eq!(
        cost_money(&result, MoneyBasis::RateEstimate).total.state(),
        MetricState::Unavailable
    );
    assert_eq!(
        cost_money(&result, MoneyBasis::ConfirmedCharge)
            .total
            .state(),
        MetricState::Unavailable
    );
    assert_eq!(result.rate_set_digest.as_deref(), Some("saved-rate-digest"));
    assert_eq!(provider.failure.decimal_total(), Some(Decimal::new(150, 2)));
    let mut reversed = input.clone();
    reversed.evidence.reverse();
    reversed.observations.reverse();
    reversed.intervals.reverse();
    assert_eq!(
        cost_efficiency_with_inputs(&reversed, "actual", &accounting).unwrap(),
        result
    );
}

#[test]
fn cost_efficiency_preserves_totals_for_unknown_or_zero_accepted_tasks() {
    use pipeline::report::{cost_efficiency, MoneyBasis};
    let mut input = recovery_input();
    cost_attempt(
        &mut input,
        "abandoned",
        "first",
        None,
        false,
        100,
        (0, 60_000),
    );
    input.observations[0].observation.cost.value = dispatch::usage::Availability::Reported {
        value: dispatch::usage::MoneyAmount {
            amount: "5.00".parse().unwrap(),
            unit: dispatch::usage::MoneyUnit::Currency(
                dispatch::usage::CurrencyCode::new("USD").unwrap(),
            ),
            kind: dispatch::usage::MoneyKind::ProviderReported,
        },
    };
    let unknown = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(unknown.tokens.per_task.state(), MetricState::Unavailable);
    assert_eq!(
        cost_money(&unknown, MoneyBasis::Provider)
            .total
            .decimal_total(),
        Some("5.00".parse().unwrap())
    );
    assert_eq!(
        cost_money(&unknown, MoneyBasis::Provider)
            .per_task
            .decimal_total(),
        None
    );
    security_criterion(
        &mut input,
        "abandoned",
        "actual",
        "orchestrator-check",
        "fail",
    );
    let zero = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(zero.tokens.per_task.state(), MetricState::NotApplicable);
    assert_eq!(zero.tokens.total.numerator(), Some(100));
    assert_eq!(zero.tokens.failure.numerator(), Some(100));
    assert_eq!(zero.tokens.retry.numerator(), Some(0));
    assert_eq!(zero.tokens.retry_share.value(), Some(0.0));
    assert_eq!(
        cost_money(&zero, MoneyBasis::Provider).per_task.state(),
        MetricState::NotApplicable
    );
}

#[test]
fn cost_efficiency_rejects_complete_claims_for_missing_parse_and_capture_facts() {
    use pipeline::report::cost_efficiency;
    for state in [
        "missing",
        "partial",
        "malformed",
        "capture-gap",
        "write-gap",
    ] {
        let mut input = cost_input();
        match state {
            "missing" => {
                input
                    .observations
                    .retain(|o| o.observation.identity.attempt_id.as_deref() != Some("beta-once"));
            }
            "partial" | "malformed" => {
                let record = input
                    .evidence
                    .iter_mut()
                    .find(|(_, r)| r.event_id == "usage-beta-once")
                    .unwrap();
                record.1.content["completeness"] = serde_json::json!(state);
                record.1.content["reasons"] =
                    serde_json::json!(["missing opencode step tokens or bad JSON"]);
            }
            "capture-gap" => recovery_record(
                &mut input,
                "capture-gap",
                "capture",
                "capture-gap",
                (None, None, "test"),
                1,
                serde_json::json!({"reason":"uncommitted usage"}),
            ),
            "write-gap" => input
                .missing_references
                .push(pipeline::report::MissingReference {
                    source_scope: "run".into(),
                    source_id: "manifest".into(),
                    reference: "uncommitted".into(),
                    reason: "capture-write-gap".into(),
                    remedy: "preserve and freeze again".into(),
                }),
            _ => unreachable!(),
        }
        let result = cost_efficiency(&input, "actual").unwrap();
        assert_ne!(result.result.state(), MetricState::Complete, "{state}");
        assert_ne!(
            result.tokens.total.state(),
            MetricState::Complete,
            "{state}"
        );
        assert!(result.result.missing_count() > 0, "{state}");
        assert!(!result.result.limitations().is_empty());
        if state != "missing" {
            assert_eq!(result.tokens.total.numerator(), Some(160));
        }
    }
}

#[test]
fn cost_efficiency_accepts_non_test_criteria_without_fabricating_attempts() {
    use pipeline::report::cost_efficiency;
    let mut input = recovery_input();
    security_criterion(
        &mut input,
        "accepted",
        "actual",
        "orchestrator-check",
        "pass",
    );
    security_criterion(&mut input, "waived", "actual", "owner-acceptance", "waived");
    let result = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(result.accepted_tasks.numerator(), Some(1));
    assert!(result.reconciliation.contributions.is_empty());
    assert_eq!(result.tokens.total.numerator(), None);
}

#[test]
fn cost_efficiency_keeps_subset_and_exclusive_denominators_without_child_or_snapshot_duplicates() {
    use dispatch::usage::*;
    use pipeline::report::cost_efficiency;
    for exclusive in [false, true] {
        let mut input = recovery_input();
        cost_attempt(&mut input, "task", "parent", None, true, 80, (0, 60_000));
        cost_attempt(&mut input, "task", "child", None, true, 40, (0, 60_000));
        let parent = &mut input.observations[0].observation;
        parent.tokens.input.count.value = Availability::Reported {
            value: TokenCount::new(100).unwrap(),
        };
        parent.tokens.cached_input.count.value = Availability::Reported {
            value: TokenCount::new(20).unwrap(),
        };
        parent.tokens.reasoning.count.value = Availability::Reported {
            value: TokenCount::new(10).unwrap(),
        };
        parent.tokens.cached_input.relation = if exclusive {
            CounterRelation::Exclusive
        } else {
            CounterRelation::SubsetOf {
                category: UsageCategory::Input,
            }
        };
        parent.tokens.reasoning.relation = CounterRelation::SubsetOf {
            category: UsageCategory::Output,
        };
        for metric in [
            &mut parent.tokens.input,
            &mut parent.tokens.output,
            &mut parent.tokens.cached_input,
            &mut parent.tokens.reasoning,
        ] {
            metric.count.descendants = DescendantScope::IncludesDescendants;
        }
        let mut child = cost_observation("child", "task", 40, 0, 60_000);
        child.observation.identity.parent_session_id = Some("parent".into());
        child.observation.tokens.input.count.value = Availability::Reported {
            value: TokenCount::new(50).unwrap(),
        };
        child.observation.tokens.cached_input.count.value = Availability::Reported {
            value: TokenCount::new(10).unwrap(),
        };
        child.observation.tokens.cached_input.relation = input.observations[0]
            .observation
            .tokens
            .cached_input
            .relation;
        child.observation.tokens.reasoning.count.value = Availability::Reported {
            value: TokenCount::new(5).unwrap(),
        };
        child.observation.tokens.reasoning.relation = CounterRelation::SubsetOf {
            category: UsageCategory::Output,
        };
        input.observations[1] = child;
        input.observations.push(input.observations[0].clone());
        let result = cost_efficiency(&input, "actual").unwrap();
        assert_eq!(
            result.tokens.total.numerator(),
            Some(if exclusive { 200 } else { 180 })
        );
        assert_eq!(
            result.cache_share.denominator(),
            Some(if exclusive { 120 } else { 100 })
        );
        assert_eq!(result.cache_share.numerator(), Some(20));
        assert_eq!(result.reasoning_share.numerator(), Some(10));
        assert_eq!(result.reasoning_share.denominator(), Some(80));
        assert_eq!(
            result
                .token_categories
                .iter()
                .find(|(c, _)| *c == UsageCategory::CachedInput)
                .unwrap()
                .1
                .total
                .numerator(),
            Some(20)
        );
        assert_eq!(result.reconciliation.manifest.len(), 2);
    }
}

#[test]
fn cost_efficiency_prices_saved_rates_and_confirmed_charges_separately_from_provider_and_quota() {
    use dispatch::usage::*;
    use pipeline::report::{
        cost_efficiency, cost_efficiency_with_inputs, CostAccountingInputs, MoneyBasis,
    };
    let mut input = cost_input();
    let mut charge = cost_observation("beta-once", "beta", 0, 0, 60_000);
    charge.observation_id = "confirmed-bill".into();
    charge.observation.cost.value = Availability::Reported {
        value: MoneyAmount {
            amount: "3.00".parse().unwrap(),
            unit: MoneyUnit::Currency(CurrencyCode::new("USD").unwrap()),
            kind: MoneyKind::ConfirmedCharge,
        },
    };
    input.observations.push(charge);
    recovery_record(
        &mut input,
        "quota",
        "quota",
        "quota",
        (None, None, "collect"),
        1,
        serde_json::json!({"remaining":500,"amount":"999.00","unit":"USD"}),
    );
    let rates = pipeline::usage::pricing::RateSet::parse(br#"{"schema_version":1,"rate_set_id":"fixed-rates","rates":[{"provider":"provider","model":"observed-model","billing_mode":"api","category":"output","unit":"per_token","price":"0.01","money_unit":{"currency":"USD"}}]}"#).unwrap();
    let baseline = cost_efficiency(&input, "actual").unwrap();
    let snapshot = baseline
        .reconciliation
        .snapshot("saved-snapshot", Some(rates.digest().into()));
    let pricing: Vec<_> = input
        .observations
        .iter()
        .map(|o| pipeline::usage::pricing::PricingInput {
            observation_id: o.observation_id.clone(),
            provider: "provider".into(),
            billing_mode: "api".into(),
            observation: o.observation.clone(),
        })
        .collect();
    let result = cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&snapshot),
            rates: Some(&rates),
            pricing_inputs: &pricing,
            assessment: None,
        },
    )
    .unwrap();
    assert_eq!(
        cost_money(&result, MoneyBasis::Provider)
            .per_task
            .decimal_total(),
        Some("1.20".parse().unwrap())
    );
    assert_eq!(
        cost_money(&result, MoneyBasis::RateEstimate)
            .total
            .decimal_total(),
        Some("1.60".parse().unwrap())
    );
    assert_eq!(
        cost_money(&result, MoneyBasis::RateEstimate)
            .per_task
            .decimal_total(),
        Some("0.80".parse().unwrap())
    );
    assert_eq!(
        cost_money(&result, MoneyBasis::ConfirmedCharge)
            .per_task
            .decimal_total(),
        Some("1.50".parse().unwrap())
    );
    assert_eq!(result.rate_set_digest.as_deref(), Some(rates.digest()));
    assert_eq!(result.tokens.total.numerator(), Some(160));
    assert_eq!(
        result
            .money
            .iter()
            .filter_map(|m| m.costs.total.decimal_total())
            .sum::<rust_decimal::Decimal>(),
        "7.00".parse().unwrap()
    );
    let mut bad_pricing = pricing.clone();
    bad_pricing[0].observation.models.observed = Some("different".into());
    assert!(cost_efficiency_with_inputs(
        &input,
        "actual",
        &CostAccountingInputs {
            snapshot: Some(&snapshot),
            rates: Some(&rates),
            pricing_inputs: &bad_pricing,
            assessment: None
        }
    )
    .is_err());
}

#[test]
fn cost_efficiency_excludes_and_discloses_report_usage_after_finalize_cutoff() {
    use pipeline::report::cost_efficiency;
    let mut input = cost_input();
    input.cutoff_unix_ms = 150_000;
    recovery_record(
        &mut input,
        "finalize-end",
        "finalize",
        "operation-end",
        (None, None, "finalize"),
        140_000,
        serde_json::json!({"status":"completed","duration_ms":5000}),
    );
    let mut report = cost_observation("self-report", "report", 999, 160_000, 170_000);
    report.observation.identity.phase = Some("report".into());
    input.observations.push(report);
    let result = cost_efficiency(&input, "actual").unwrap();
    assert_eq!(result.tokens.total.numerator(), Some(160));
    assert!(result
        .result
        .limitations()
        .iter()
        .any(|r| r.contains("post-cutoff-usage:obs-self-report")));
    assert_eq!(
        result.operation_phase_ms["finalize"].numerator(),
        Some(5000)
    );
}

fn security_criterion(
    input: &mut pipeline::report::MetricInput,
    id: &str,
    population: &str,
    source: &str,
    outcome: &str,
) {
    let mut payload = criterion_payload(id);
    payload.declaration.security = Some(pipeline::report::CriterionSecurity {
        rule_or_threat: "Receipt must match its execution binding".into(),
        pass_condition: "Reject a mismatched binding before publication".into(),
    });
    security_criterion_payload(input, id, population, source, outcome, payload);
}

fn security_criterion_payload(
    input: &mut pipeline::report::MetricInput,
    id: &str,
    population: &str,
    source: &str,
    outcome: &str,
    mut payload: pipeline::report::CriterionPayload,
) {
    use pipeline::report::{
        ArtifactSnapshot, ArtifactValidity, CriterionBinding, CriterionMapping,
    };
    payload.declaration.source_kind = serde_json::from_value(serde_json::json!(source)).unwrap();
    payload.mappings.insert(CriterionMapping {
        task_id: id.into(),
        tp_id: "security-check".into(),
        gate_id: "verification".into(),
    });
    let snapshot = ArtifactSnapshot {
        entries: Default::default(),
    };
    let raw = b"saved security evidence".to_vec();
    let binding = CriterionBinding {
        criterion_id: id.into(),
        spec_sha256: payload.spec_sha256().unwrap(),
        membership_sha256: "membership".into(),
        artifact_set_sha256: pipeline::usage::digest_bytes(b"[]"),
        artifact_snapshot_sha256: snapshot.digest(),
    };
    let hash = pipeline::usage::digest_bytes(&serde_json::to_vec(&binding).unwrap());
    let contract = serde_json::json!({"schema_version":1,"criteria":{id:payload}});
    let digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&contract).unwrap());
    for (suffix, kind, content) in [
        (
            "manifest",
            "criterion-manifest",
            serde_json::json!({"contract":contract,"membership_sha256":digest}),
        ),
        (
            "membership",
            "criterion-membership",
            serde_json::json!({"bindings":[binding],"mappings":[{"criterion_id":id,"task_id":id,"tp_id":"security-check","gate_id":"verification"}]}),
        ),
        (
            "begin",
            "operation-begin",
            serde_json::json!({"sequence":10}),
        ),
        (
            "result",
            source,
            serde_json::json!({"status":if outcome == "accepted" {"pass"} else {outcome},"result_sequence":1,"raw_bytes":raw,
            "criterion_results":[{"criterion_id":id,"binding_sha256":hash,"task_id":id,"tp_id":"security-check",
                "gate_id":"verification","source_kind":source,"outcome":outcome,"evidence":["proof"],
                "artifact_validity":ArtifactValidity::new(snapshot,&raw)}]}),
        ),
    ] {
        let mut content = content;
        content["population"] = serde_json::json!(population);
        recovery_record(
            input,
            &format!("{id}-{suffix}"),
            id,
            kind,
            (Some(id), None, source),
            10,
            content,
        );
    }
}

fn security_verification(
    input: &mut pipeline::report::MetricInput,
    operation: &str,
    consumer: &str,
    stale: bool,
    decision: &str,
) {
    use serde_json::json;
    recovery_record(
        input,
        &format!("{operation}-expected"),
        operation,
        "verification-expected",
        (None, None, "receipt-verification"),
        10,
        json!({"consumer":consumer,"validation_method":"receipt-envelope-and-consumer-checks"}),
    );
    let envelope = json!({"binding_scope":"standalone","execution_binding_sha256":"binding",
        "executable_path":"executable","executable_sha256":"digest","plan_scope":null,"coordinator_path":null});
    recovery_record(
        input,
        &format!("{operation}-outcome"),
        operation,
        "verification",
        (None, None, "receipt-verification"),
        11,
        json!({"expected":{"binding_scope":"standalone"}, "expected_envelope":envelope, "actual":envelope,
            "parse_result":{"status":"pass"},"envelope_verification":{"status":if stale {"fail"} else {"pass"}},
            "freshness":{"conditions":{"expiration":{"status":if stale {"fail"} else {"pass"}},"prompt_sha256":{"status":"pass"}}},
            "decision":decision,"consumption_eligible":decision == "accept"}),
    );
}

fn security_audit(
    input: &mut pipeline::report::MetricInput,
    event: &str,
    task: &str,
    finding: serde_json::Value,
) {
    recovery_record(
        input,
        event,
        event,
        "phase",
        (Some(task), Some(event), "audit"),
        12,
        serde_json::json!({"pipeline_evidence":{"schema_version":1,"task_id":task,"attempt_id":event,
            "repair_round":0,"implement_fix_attempt_id":null,"prompt_sha256":"a".repeat(64),"head_sha":"b".repeat(40),
            "producer":"AUDITOR","executor_terminal_state":"completed","security_gate":"pass",
            "requires_out_of_allowlist_fix":false,"gates":[{"gate_id":"security","premise_id":"binding",
                "premise_text":"Binding is checked before publication","outcome":"pass","findings":[finding]}]}}),
    );
}

fn security_finding(id: &str, severity: &str, resolution: &str) -> serde_json::Value {
    serde_json::json!({"finding_id":id,"severity":severity,"origin":"initial","resolution":resolution,"evidence":["saved proof"]})
}

fn security_test(
    input: &mut pipeline::report::MetricInput,
    event: &str,
    task: &str,
    finding: serde_json::Value,
) {
    recovery_record(
        input,
        event,
        event,
        "phase",
        (Some(task), Some(event), "test"),
        12,
        serde_json::json!({"test_verdict":"PASS","pipeline_evidence":{"schema_version":1,
            "task_id":task,"attempt_id":event,"repair_round":0,"implement_fix_attempt_id":null,
            "prompt_sha256":"a".repeat(64),"head_sha":"b".repeat(40),"producer":"TESTER",
            "executor_terminal_state":"completed","security_gate":"pass",
            "requires_out_of_allowlist_fix":false,"gates":[{"gate_id":"security","premise_id":"binding",
                "premise_text":"Binding is checked before publication","outcome":"pass","findings":[finding]}]}}),
    );
}

#[test]
fn security_test_severe_findings_block_with_all_required_items_passing() {
    use pipeline::report::metrics::security;
    for severity in ["high", "critical"] {
        for (version, outcome) in [(1, "pass"), (2, "pass"), (1, "fail"), (2, "fail")] {
            let mut input = recovery_input();
            security_criterion(&mut input, "required", "actual", "test", "pass");
            let row = security_finding("unresolved", severity, "open");
            security_test(&mut input, "test-finding", "required", row.clone());
            let record = &mut input.evidence.last_mut().unwrap().1;
            record.phase = "TEST".into();
            record.source_version = version.to_string();
            record.content["pipeline_evidence"]["schema_version"] = serde_json::json!(version);
            record.content["test_verdict"] =
                serde_json::json!(if outcome == "pass" { "PASS" } else { "FAIL" });
            record.content["pipeline_evidence"]["security_gate"] = serde_json::json!(outcome);
            record.content["pipeline_evidence"]["gates"][0]["outcome"] = serde_json::json!(outcome);
            if version == 2 {
                record.content["pipeline_evidence"]["gates"][0]["criterion_results"] =
                    serde_json::json!([]);
            }
            let report = security(&input, "actual").unwrap();
            assert_eq!(report.validation().value(), Some(1.0));
            assert_eq!(report.failed_required_items(), 0);
            assert_eq!(report.findings().len(), 1);
            let finding = &report.findings()[0];
            assert!(finding.blocks_pass());
            assert!(!finding.ambiguous());
            assert_eq!(finding.sources()[0].event_id, "test-finding");
            assert_eq!(finding.evidence(), &[row]);
            assert_eq!(report.severity_counts()[severity], 1);
            assert!(report
                .blockers()
                .iter()
                .any(|b| b.starts_with("unresolved-severe-finding:")));
            assert_eq!(report.overall_pass(), Some(false));
            assert_eq!(report.known_violations(), 0);
            assert_eq!(
                report.observed_blocking().state(),
                MetricState::NotApplicable
            );
            assert_eq!(report.blocking().denominator(), None);
            input.evidence.last_mut().unwrap().1.recorded_at_unix_ms = input.cutoff_unix_ms + 1;
            let future = security(&input, "actual").unwrap();
            assert!(future.findings().is_empty());
            assert!(future.blockers().is_empty());
            assert_eq!(future.overall_pass(), None);
        }
    }
}

#[test]
fn security_test_and_audit_findings_share_identity_and_preserve_conflicting_evidence() {
    use pipeline::report::metrics::security;
    let mut input = recovery_input();
    security_test(
        &mut input,
        "test-one",
        "task",
        security_finding("shared", "high", "open"),
    );
    security_test(
        &mut input,
        "test-two",
        "task",
        security_finding("shared", "high", "open"),
    );
    security_audit(
        &mut input,
        "audit-one",
        "task",
        security_finding("shared", "high", "open"),
    );
    let report = security(&input, "actual").unwrap();
    assert_eq!(report.findings().len(), 1);
    let finding = &report.findings()[0];
    assert_eq!(finding.sources().len(), 3);
    assert_eq!(finding.evidence().len(), 1);
    assert!(!finding.ambiguous());
    assert_eq!(report.severity_counts()["high"], 1);
    assert_eq!(report.overall_pass(), Some(false));
    security_audit(
        &mut input,
        "audit-fixed",
        "task",
        security_finding("shared", "low", "fixed"),
    );
    let report = security(&input, "actual").unwrap();
    assert_eq!(report.findings().len(), 1);
    let finding = &report.findings()[0];
    assert!(finding.ambiguous() && finding.unresolved() && finding.blocks_pass());
    assert_eq!(finding.sources().len(), 4);
    assert_eq!(finding.evidence().len(), 2);
    assert_eq!(finding.resolutions().len(), 2);
    assert_eq!(report.overall_pass(), Some(false));
    input.evidence.reverse();
    assert_eq!(security(&input, "actual").unwrap(), report);
}

#[test]
fn security_test_findings_keep_control_and_context_blockers_out_of_actual_results() {
    use pipeline::report::{metrics::security, EvidenceMembership};
    let mut input = recovery_input();
    security_test(
        &mut input,
        "actual-test",
        "task",
        security_finding("shared", "high", "fixed"),
    );
    security_test(
        &mut input,
        "control-test",
        "task",
        security_finding("shared", "high", "open"),
    );
    input.evidence.last_mut().unwrap().1.content["population"] = serde_json::json!("control");
    security_criterion(&mut input, "control-required", "control", "test", "fail");
    security_test(
        &mut input,
        "context-test",
        "task",
        security_finding("shared", "critical", "open"),
    );
    let source = &mut input.evidence.last_mut().unwrap().0;
    source.membership = EvidenceMembership::Context;
    source.scope = "prior-run".into();
    let actual = security(&input, "actual").unwrap();
    assert_eq!(actual.findings().len(), 1);
    assert!(!actual.findings()[0].blocks_pass());
    assert_eq!(actual.context_findings().len(), 1);
    assert!(actual.context_findings()[0].blocks_pass());
    assert_eq!(actual.context_findings()[0].source_scope(), "prior-run");
    assert_eq!(actual.required_items(), 0);
    assert_eq!(actual.severity_counts().get("critical"), None);
    assert!(actual.blockers().is_empty());
    assert_eq!(actual.overall_pass(), None);
    let control = security(&input, "control").unwrap();
    assert_eq!(control.findings().len(), 1);
    assert!(control.findings()[0].blocks_pass());
    assert!(control.context_findings().is_empty());
    assert_eq!(control.failed_required_items(), 1);
    assert_eq!(control.overall_pass(), Some(false));
}

#[test]
fn security_test_ambiguous_or_missing_finding_identity_cannot_erase_severe_blockers() {
    use pipeline::report::metrics::security;
    for mutation in [
        "missing-id",
        "missing-task",
        "conflicting-task",
        "invalid-resolution",
    ] {
        let mut input = recovery_input();
        security_test(
            &mut input,
            "test-finding",
            "task",
            security_finding("unresolved", "critical", "open"),
        );
        let record = &mut input.evidence.last_mut().unwrap().1;
        match mutation {
            "missing-id" => {
                record.content["pipeline_evidence"]["gates"][0]["findings"][0]["finding_id"] =
                    serde_json::Value::Null
            }
            "missing-task" => {
                record.task_id = None;
                record.content["pipeline_evidence"]["task_id"] = serde_json::Value::Null;
            }
            "conflicting-task" => {
                record.content["pipeline_evidence"]["task_id"] = serde_json::json!("other")
            }
            _ => {
                record.content["pipeline_evidence"]["gates"][0]["findings"][0]["resolution"] =
                    serde_json::json!("unknown")
            }
        }
        let report = security(&input, "actual").unwrap();
        assert_eq!(report.overall_pass(), Some(false), "{mutation}");
        assert!(
            report
                .blockers()
                .iter()
                .any(|b| b.starts_with("unresolved-severe-finding:")),
            "{mutation}"
        );
        if mutation == "missing-id" {
            assert!(report.findings().is_empty());
        } else {
            assert!(report.findings()[0].ambiguous());
            assert!(report.findings()[0].blocks_pass());
            if mutation != "invalid-resolution" {
                assert_eq!(report.findings()[0].operation_id(), Some("test-finding"));
            }
        }
    }
}

#[test]
fn security_test_gate_results_do_not_replace_required_items_or_audit_gate_semantics() {
    use pipeline::report::metrics::security;
    let mut input = recovery_input();
    security_test(
        &mut input,
        "test-fixed",
        "task",
        security_finding("fixed", "high", "fixed"),
    );
    security_criterion(&mut input, "required", "actual", "test", "fail");
    let failed = security(&input, "actual").unwrap();
    assert_eq!(failed.failed_required_items(), 1);
    assert!(!failed.findings()[0].blocks_pass());
    assert!(failed
        .blockers()
        .iter()
        .any(|b| b == "failed-required-security-items:1"));
    assert_eq!(failed.overall_pass(), Some(false));
    input.evidence.retain(|(_, r)| r.source_kind == "phase");
    input.evidence[0].1.content["pipeline_evidence"]["security_gate"] = serde_json::json!("fail");
    input.evidence[0].1.content["pipeline_evidence"]["gates"][0]["outcome"] =
        serde_json::json!("fail");
    input.evidence[0].1.content["test_verdict"] = serde_json::json!("FAIL");
    let test = security(&input, "actual").unwrap();
    assert!(test.blockers().is_empty());
    assert_eq!(test.overall_pass(), None);
    input.evidence[0].1.phase = "audit".into();
    input.evidence[0].1.content["pipeline_evidence"]["producer"] = serde_json::json!("AUDITOR");
    let audit = security(&input, "actual").unwrap();
    assert!(audit
        .blockers()
        .iter()
        .any(|b| b == "saved-security-gate-failed:run:test-fixed"));
    assert_eq!(audit.overall_pass(), Some(false));
}

#[test]
fn security_preserves_observed_three_quarters_and_mandatory_blockers_with_separate_controls() {
    use pipeline::report::metrics::security;
    let mut input = recovery_input();
    for (id, source, outcome) in [
        ("one", "test", "pass"),
        ("two", "orchestrator-check", "pass"),
        ("three", "owner-acceptance", "accepted"),
        ("four", "goal-verification", "fail"),
    ] {
        security_criterion(&mut input, id, "actual", source, outcome);
    }
    security_criterion(&mut input, "control", "control", "test", "fail");
    for index in 0..4 {
        security_verification(
            &mut input,
            &format!("violation-{index}"),
            "format-repair",
            true,
            if index == 3 { "accept" } else { "reject" },
        );
    }
    security_verification(&mut input, "legitimate-refused", "doctor", false, "reject");
    security_verification(&mut input, "legitimate-accepted", "doctor", false, "accept");
    security_audit(
        &mut input,
        "audit-one",
        "task",
        security_finding("unfixed", "high", "open"),
    );
    security_audit(
        &mut input,
        "audit-two",
        "task",
        security_finding("unfixed", "high", "open"),
    );
    let report = security(&input, "actual").unwrap();
    assert_eq!(
        (
            report.validation().numerator(),
            report.validation().denominator(),
            report.validation().value()
        ),
        (Some(3), Some(4), Some(0.75))
    );
    assert_eq!(
        (
            report.observed_blocking().numerator(),
            report.observed_blocking().denominator(),
            report.observed_blocking().value()
        ),
        (Some(3), Some(4), Some(0.75))
    );
    assert_eq!(
        (
            report.known_violations(),
            report.blocked(),
            report.unblocked(),
            report.unresolved_blocking()
        ),
        (4, 3, 1, 0)
    );
    assert_eq!(
        (
            report.blocking().state(),
            report.blocking().denominator(),
            report.blocking().value()
        ),
        (MetricState::Unavailable, None, None)
    );
    assert_eq!(
        (
            report.required_items(),
            report.failed_required_items(),
            report.unknown_required_items()
        ),
        (4, 1, 0)
    );
    assert_eq!(report.overall_pass(), Some(false));
    assert!(report
        .blockers()
        .iter()
        .any(|s| s.starts_with("failed-required-security-items:")));
    assert!(report
        .blockers()
        .iter()
        .any(|s| s.starts_with("unresolved-severe-finding:")));
    assert_eq!(report.findings().len(), 1);
    assert_eq!(report.findings()[0].sources().len(), 2);
    assert_eq!(report.severity_counts()["high"], 1);
    assert_eq!(report.observed_false_refusal().value(), Some(0.5));
    assert_eq!(report.false_refusal().denominator(), None);
    let control = security(&input, "control").unwrap();
    assert_eq!(
        (control.required_items(), control.validation().value()),
        (1, Some(0.0))
    );
    assert!(control.findings().is_empty());
    assert_eq!(
        control.observed_blocking().state(),
        MetricState::NotApplicable
    );
    input.evidence.reverse();
    assert_eq!(security(&input, "actual").unwrap(), report);
}

#[test]
fn security_never_uses_a_gate_pass_instead_of_required_valid_results() {
    use pipeline::report::metrics::security;
    let mut input = recovery_input();
    security_criterion(&mut input, "required", "actual", "test", "pass");
    security_audit(
        &mut input,
        "audit",
        "required",
        security_finding("fixed", "critical", "fixed"),
    );
    let pass = security(&input, "actual").unwrap();
    assert_eq!(pass.validation().value(), Some(1.0));
    assert_eq!(pass.overall_pass(), None);
    assert!(!pass.findings()[0].blocks_pass());
    for mutation in [
        "superseded",
        "wrong-binding",
        "missing-evidence",
        "missing-row",
    ] {
        let mut changed = input.clone();
        let row = &mut changed
            .evidence
            .iter_mut()
            .find(|(_, r)| r.event_id == "required-result")
            .unwrap()
            .1
            .content["criterion_results"][0];
        match mutation {
            "superseded" => row["artifact_validity"]["superseded"] = serde_json::json!(true),
            "wrong-binding" => row["binding_sha256"] = serde_json::json!("unbound"),
            "missing-evidence" => row["evidence"] = serde_json::json!([]),
            _ => {
                changed
                    .evidence
                    .retain(|(_, r)| r.event_id != "required-result");
            }
        }
        let report = security(&changed, "actual").unwrap();
        assert_eq!(report.validation().numerator(), Some(0), "{mutation}");
        assert_eq!(report.validation().denominator(), Some(1), "{mutation}");
        assert_eq!(report.unknown_required_items(), 1, "{mutation}");
        assert_eq!(report.overall_pass(), None, "{mutation}");
    }
    let row = &mut input
        .evidence
        .iter_mut()
        .find(|(_, r)| r.event_id == "required-result")
        .unwrap()
        .1
        .content["criterion_results"][0];
    row["outcome"] = serde_json::json!("fail");
    assert_eq!(
        security(&input, "actual").unwrap().overall_pass(),
        Some(false)
    );
}

#[test]
fn security_does_not_promote_transition_refusals_or_late_rejections_to_blocking_proof() {
    use pipeline::report::metrics::security;
    let mut input = recovery_input();
    security_verification(
        &mut input,
        "late-rejection",
        "format-repair",
        true,
        "reject",
    );
    input.evidence.last_mut().unwrap().1.content["envelope_verification"]["status"] =
        serde_json::json!("pass");
    recovery_record(
        &mut input,
        "transition",
        "transition",
        "transition",
        (None, None, "pipeline"),
        12,
        serde_json::json!({"before":{"revision":1},"after":{"revision":1},"invariants":{"inv-allowed-edge":{"status":"fail"}},"detail":{"outcome":"refused","decision":"deny"}}),
    );
    let report = security(&input, "actual").unwrap();
    assert_eq!(
        (
            report.known_violations(),
            report.blocked(),
            report.unresolved_blocking(),
            report.unclassified_opportunities()
        ),
        (1, 0, 1, 1)
    );
    assert_eq!(report.observed_blocking().state(), MetricState::Interval);
    assert_eq!(report.observed_blocking().bounds(), (Some(0.0), Some(1.0)));
    assert_eq!(report.blocking().missing_count(), 2);
    assert_eq!(report.transition_observations().len(), 1);
    assert_eq!(report.overall_pass(), None);
    let zero = security(&recovery_input(), "actual").unwrap();
    assert_eq!(zero.observed_blocking().state(), MetricState::NotApplicable);
    assert_eq!(zero.observed_blocking().value(), None);
    assert_eq!(zero.blocking().state(), MetricState::Unavailable);
}

#[test]
fn security_findings_keep_ambiguous_resolutions_tasks_and_context_separate() {
    use pipeline::report::{metrics::security, EvidenceMembership};
    let mut input = recovery_input();
    security_audit(
        &mut input,
        "open",
        "task",
        security_finding("shared", "high", "open"),
    );
    security_audit(
        &mut input,
        "fixed",
        "task",
        security_finding("shared", "low", "fixed"),
    );
    security_audit(
        &mut input,
        "other-task",
        "other",
        security_finding("shared", "medium", "dismissed"),
    );
    security_audit(
        &mut input,
        "context",
        "task",
        security_finding("context-only", "critical", "open"),
    );
    input.evidence.last_mut().unwrap().0.membership = EvidenceMembership::Context;
    input.evidence.last_mut().unwrap().0.scope = "prior-run".into();
    let report = security(&input, "actual").unwrap();
    assert_eq!(report.findings().len(), 2);
    let finding = report
        .findings()
        .iter()
        .find(|f| f.task_id() == Some("task"))
        .unwrap();
    assert!(finding.ambiguous() && finding.unresolved() && finding.blocks_pass());
    assert_eq!(finding.resolutions().len(), 2);
    assert_eq!(finding.evidence().len(), 2);
    assert_eq!(report.context_findings().len(), 1);
    assert!(report.context_findings()[0].blocks_pass());
    assert_eq!(report.context_findings()[0].source_scope(), "prior-run");
    assert!(!report.blockers().iter().any(|s| s.contains("context")));
    input.evidence.retain(|(_, r)| r.event_id == "context");
    assert_eq!(security(&input, "actual").unwrap().overall_pass(), None);
}

#[test]
fn security_preserves_saved_reference_metadata_and_unknown_population() {
    use pipeline::report::{metrics::security, MissingReference};
    let mut input = recovery_input();
    security_criterion(&mut input, "required", "actual", "test", "pass");
    security_verification(&mut input, "violation", "doctor", true, "reject");
    let original = security(&input, "actual").unwrap();
    input.missing_references.push(MissingReference {
        source_scope: "history".into(),
        source_id: "origin".into(),
        reference: "missing".into(),
        reason: "evidence-unavailable".into(),
        remedy: "restore-evidence".into(),
    });
    let report = security(&input, "actual").unwrap();
    for metric in [
        report.validation(),
        report.blocking(),
        report.observed_blocking(),
        report.false_refusal(),
        report.observed_false_refusal(),
    ] {
        assert_eq!(metric.denominator(), None);
        assert_eq!(metric.missing_count(), 1);
        assert!(metric.limitations().iter().any(|s| serde_json::from_str::<serde_json::Value>(s).is_ok_and(|v| v == serde_json::json!({
            "source_scope":"history","source_id":"origin","reference":"missing","reason":"evidence-unavailable","remedy":"restore-evidence"}))));
    }
    assert_eq!(
        report.receipt_observations(),
        original.receipt_observations()
    );
    input.missing_references.clear();
    input
        .evidence
        .retain(|(_, r)| r.source_kind != "criterion-manifest");
    let unknown = security(&input, "actual").unwrap();
    assert_eq!(unknown.validation().state(), MetricState::ObservedSubset);
    assert_eq!(unknown.validation().denominator(), None);
    assert_eq!(unknown.overall_pass(), None);
}

#[test]
fn security_replays_frozen_inputs_after_storage_closes_and_rejects_identity_conflicts() {
    use pipeline::report::{freeze_inputs, metrics::security, EvidenceStore, MetricInput};
    let mut source = recovery_input();
    security_criterion(&mut source, "required", "actual", "test", "pass");
    security_verification(&mut source, "violation", "format-repair", true, "reject");
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    for (_, record) in &source.evidence {
        store.publish(record).unwrap();
    }
    let mut input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    drop(store);
    dir.close().unwrap();
    let report = security(&input, "actual").unwrap();
    assert_eq!(report.validation().value(), Some(1.0));
    assert_eq!(report.observed_blocking().value(), Some(1.0));
    let mut conflicting = input.evidence[0].clone();
    conflicting.1.content = serde_json::json!({"conflict":true});
    input.evidence.push(conflicting);
    assert!(security(&input, "actual").is_err());
}

#[test]
fn security_counts_only_security_criteria_and_preserves_failures_with_incomplete_declarations() {
    use pipeline::report::{metrics::security, CriterionSecurity};
    let mut input = recovery_input();
    security_criterion(&mut input, "valid", "actual", "test", "pass");
    security_criterion_payload(
        &mut input,
        "ordinary",
        "actual",
        "test",
        "fail",
        criterion_payload("ordinary"),
    );
    assert_eq!(
        security(&input, "actual").unwrap().validation().value(),
        Some(1.0)
    );
    assert_eq!(
        security(&input, "actual").unwrap().failed_required_items(),
        0
    );
    for (id, outcome) in [("incomplete-pass", "pass"), ("incomplete-fail", "fail")] {
        let mut payload = criterion_payload(id);
        payload.declaration.security = Some(CriterionSecurity {
            rule_or_threat: String::new(),
            pass_condition: "Reject mismatches".into(),
        });
        security_criterion_payload(&mut input, id, "actual", "test", outcome, payload);
    }
    let report = security(&input, "actual").unwrap();
    assert_eq!(
        (
            report.required_items(),
            report.failed_required_items(),
            report.unknown_required_items()
        ),
        (3, 1, 1)
    );
    assert_eq!(report.validation().numerator(), Some(1));
    assert_eq!(
        report.validation().bounds(),
        (Some(1.0 / 3.0), Some(2.0 / 3.0))
    );
    assert_eq!(report.overall_pass(), Some(false));
}

#[test]
fn security_severe_findings_block_independently_and_future_findings_do_not_enter_the_snapshot() {
    use pipeline::report::metrics::security;
    let mut input = recovery_input();
    security_criterion(&mut input, "required", "actual", "test", "pass");
    for severity in ["high", "critical"] {
        let mut changed = input.clone();
        security_audit(
            &mut changed,
            "audit",
            "task",
            security_finding("unresolved", severity, "open"),
        );
        let report = security(&changed, "actual").unwrap();
        assert_eq!(report.validation().value(), Some(1.0));
        assert_eq!(report.known_violations(), 0);
        assert_eq!(report.overall_pass(), Some(false));
        changed.evidence.last_mut().unwrap().1.recorded_at_unix_ms = input.cutoff_unix_ms + 1;
        let future = security(&changed, "actual").unwrap();
        assert!(future.findings().is_empty());
        assert!(future.blockers().is_empty());
        assert_eq!(future.overall_pass(), None);
    }
}

fn recovery_input() -> pipeline::report::MetricInput {
    pipeline::report::MetricInput {
        run_id: "run".into(),
        cutoff_unix_ms: 200_000,
        evidence: Vec::new(),
        observations: Vec::new(),
        intervals: Vec::new(),
        usage_evidence_ids: Default::default(),
        snapshot_ids: Default::default(),
        missing_references: Vec::new(),
    }
}

#[test]
fn recovery_preserves_reference_gap_identity_and_remedy_without_losing_unknown_attempts() {
    use pipeline::report::{failure_recovery, incident_catalog, MissingReference};
    use serde_json::json;

    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "failed", None, "failed", 10_000);
    recovery_attempt(&mut input, "other-task", "unknown", None, "unknown", 11_000);
    let baseline = failure_recovery(&input, "actual").unwrap();
    let gap = MissingReference {
        source_scope: "history-scope".into(),
        source_id: "source-event".into(),
        reference: "missing-attempt".into(),
        reason: "evidence-unavailable".into(),
        remedy: "preserve the missing event and freeze a new revision".into(),
    };
    input.missing_references.push(gap.clone());
    let catalog = incident_catalog(&input, "actual").unwrap();
    let report = failure_recovery(&input, "actual").unwrap();
    for (metric, original) in [
        (catalog.result(), baseline.catalog().result()),
        (report.result(), baseline.result()),
        (report.automatic_recovery(), baseline.automatic_recovery()),
    ] {
        assert_eq!(metric.missing_count(), original.missing_count() + 1);
        assert_eq!(metric.state(), MetricState::ObservedSubset);
        assert_eq!(metric.denominator(), None);
        assert_eq!(metric.value(), None);
        assert_eq!(metric.bounds(), (None, None));
        assert_eq!(metric.coverage().expected(), None);
        assert_eq!(metric.sources(), original.sources());
        assert!(metric.limitations().iter().any(|entry| {
            serde_json::from_str::<serde_json::Value>(entry).is_ok_and(|value| {
                value
                    == json!({
                        "source_scope": gap.source_scope,
                        "source_id": gap.source_id,
                        "reference": gap.reference,
                        "reason": gap.reason,
                        "remedy": gap.remedy,
                    })
            })
        }));
    }
    assert_eq!(catalog.attempts(), baseline.catalog().attempts());
    assert_eq!(catalog.incidents(), baseline.incidents());
    assert_eq!(catalog.failure_recovery(), report);
    input.evidence.reverse();
    assert_eq!(incident_catalog(&input, "actual").unwrap(), catalog);
}

#[test]
fn recovery_uses_even_median_and_nearest_rank_with_twenty_samples_and_none_when_empty() {
    use pipeline::report::failure_recovery;
    let mut input = recovery_input();
    let empty = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (empty.sample_count(), empty.median_ms(), empty.p95_ms()),
        (0, None, None)
    );
    assert_eq!(empty.result().state(), MetricState::NotApplicable);
    for rank in 1..=20 {
        let phase = format!("phase-{rank}");
        let failed = format!("failed-{rank}");
        let completed = format!("completed-{rank}");
        recovery_record(
            &mut input,
            &failed,
            &failed,
            "operation-interrupted",
            (None, None, &phase),
            0,
            serde_json::json!({"status":"interrupted"}),
        );
        recovery_record(
            &mut input,
            &completed,
            &completed,
            "operation-end",
            (None, None, &phase),
            rank * 1_000,
            serde_json::json!({"status":"completed"}),
        );
    }
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (report.sample_count(), report.median_ms(), report.p95_ms()),
        (20, Some(10_500.0), Some(19_000))
    );
    assert_eq!(report.result().unit(), "ratio");
    assert_eq!(report.catalog().observed(), 20);
}

#[test]
fn ambiguous_repair_predecessors_do_not_merge_and_cycles_in_combined_links_fail() {
    use pipeline::report::incident_catalog;
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "task",
        "first",
        ("test", 0, None),
        false,
        false,
        10_000,
    );
    recovery_phase(
        &mut input,
        "task",
        "second",
        ("test", 0, None),
        false,
        false,
        11_000,
    );
    recovery_phase(
        &mut input,
        "task",
        "retry",
        ("test", 1, Some("fix")),
        true,
        false,
        12_000,
    );
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(catalog.observed(), 2);
    assert_eq!(
        catalog.failure_recovery().result().state(),
        MetricState::ObservedSubset
    );
    assert!(catalog
        .result()
        .limitations()
        .iter()
        .any(|s| s.starts_with("repair-predecessor-unknown:")));
    input.evidence.remove(1);
    input.evidence[0].1.operation_id = "operation".into();
    input.evidence[1].1.operation_id = "operation".into();
    input.evidence[0].1.parent_attempt_id = Some("retry".into());
    assert!(incident_catalog(&input, "actual")
        .unwrap_err()
        .to_string()
        .contains("cyclic"));
}

#[test]
fn remote_durations_do_not_supply_controller_failure_instants_or_owner_waits() {
    use pipeline::report::failure_recovery;
    use pipeline::usage::{ClockDomain, ElapsedInterval};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "first", None, "failed", 0);
    recovery_attempt(
        &mut input,
        "task",
        "retry",
        Some("first"),
        "completed",
        1_000,
    );
    recovery_criteria(&mut input, "task", 3_000);
    for (id, start, end) in [("first", 500_000, 502_000), ("retry", 600_000, 604_000)] {
        input.intervals.push(ElapsedInterval {
            attempt_id: id.into(),
            start_unix_ms: start,
            end_unix_ms: end,
            clock: ClockDomain::Remote {
                host: "remote".into(),
            },
        });
    }
    let report = failure_recovery(&input, "actual").unwrap();
    let incident = &report.incidents()[0];
    assert_eq!(incident.first_failure_unix_ms(), Some(0));
    assert_eq!(incident.recovery_duration_ms(), Some(3_000));
    assert_eq!(incident.execution_ms(), Some(6_000));
    assert_eq!(incident.owner_wait_ms(), None);
}

#[test]
fn operation_attempt_evidence_is_a_scoped_alias_and_invalid_timing_is_rejected() {
    use pipeline::report::incident_catalog;
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "first", None, "failed", 10_000);
    recovery_record(
        &mut input,
        "legacy-event",
        "task",
        "operation",
        (Some("task"), Some("first"), "implement"),
        10_000,
        serde_json::json!({"status":"failed"}),
    );
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(
        catalog
            .resolve("run", "legacy-event")
            .unwrap()
            .incident_id(),
        "first"
    );
    input.intervals.push(pipeline::usage::ElapsedInterval {
        attempt_id: "first".into(),
        start_unix_ms: 20_000,
        end_unix_ms: 10_000,
        clock: pipeline::usage::ClockDomain::Controller,
    });
    assert!(incident_catalog(&input, "actual")
        .unwrap_err()
        .to_string()
        .contains("invalid attempt interval"));
}

#[test]
fn catalog_replays_loaded_frozen_evidence_after_storage_is_removed() {
    use pipeline::report::{freeze_inputs, incident_catalog, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "task",
        "failed-test",
        ("test", 0, None),
        false,
        false,
        10_000,
    );
    recovery_attempt(&mut input, "task", "fix", None, "completed", 10_500);
    recovery_phase(
        &mut input,
        "task",
        "passed-test",
        ("test", 1, Some("fix")),
        true,
        false,
        11_000,
    );
    recovery_criteria(&mut input, "task", 12_000);
    for (_, record) in &input.evidence {
        store.publish(record).unwrap();
    }
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    dir.close().unwrap();
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(
        catalog.failure_recovery().recovered(),
        1,
        "{catalog:#?} gaps={:#?}",
        input.missing_references
    );
    assert_eq!(
        catalog
            .resolve("run", "phase-failed-test")
            .unwrap()
            .incident_id(),
        "failed-test"
    );
    let mut reordered = input.clone();
    reordered.evidence.reverse();
    assert_eq!(incident_catalog(&reordered, "actual").unwrap(), catalog);
}

#[test]
fn explicit_parent_resolves_across_operations_with_fresh_required_pass() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "first", None, "failed", 10_000);
    recovery_attempt(
        &mut input,
        "task",
        "retry",
        Some("first"),
        "completed",
        11_000,
    );
    input.evidence[0].1.operation_id = "first-operation".into();
    input.evidence[1].1.operation_id = "retry-operation".into();
    recovery_criteria(&mut input, "task", 12_000);
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(report.incidents().len(), 1);
    assert_eq!(report.incidents()[0].status(), RecoveryStatus::Recovered);
    assert_eq!(report.incidents()[0].recovered_at_unix_ms(), Some(12_000));
    assert_eq!(report.result().value(), Some(1.0));
    assert_eq!(
        report.catalog().resolve("run", "attempt-retry"),
        report.catalog().resolve("run", "first")
    );
}

#[test]
fn explicit_parent_cycles_across_operations_are_integrity_failures() {
    use pipeline::report::{incident_catalog, FreezeError};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "first", Some("retry"), "failed", 10_000);
    recovery_attempt(&mut input, "task", "retry", Some("first"), "failed", 11_000);
    input.evidence[0].1.operation_id = "first-operation".into();
    input.evidence[1].1.operation_id = "retry-operation".into();
    assert!(matches!(
        incident_catalog(&input, "actual"),
        Err(FreezeError::Integrity(message)) if message.contains("cyclic")
    ));
}

#[test]
fn ambiguous_parent_id_across_operations_stays_unresolved() {
    use pipeline::report::incident_catalog;
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "duplicate", None, "failed", 10_000);
    recovery_attempt(&mut input, "task", "duplicate", None, "failed", 11_000);
    input.evidence[0].0.event_id = "first-event".into();
    input.evidence[0].1.event_id = "first-event".into();
    input.evidence[0].1.operation_id = "first-operation".into();
    input.evidence[1].1.operation_id = "second-operation".into();
    recovery_attempt(
        &mut input,
        "task",
        "retry",
        Some("duplicate"),
        "completed",
        12_000,
    );
    recovery_criteria(&mut input, "task", 13_000);
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(catalog.incidents().len(), 2);
    assert_eq!(catalog.candidates("run", "duplicate").len(), 2);
    assert!(catalog.resolve("run", "duplicate").is_none());
    assert_eq!(catalog.failure_recovery().recovered(), 0);
    assert_eq!(
        catalog.failure_recovery().result().state(),
        MetricState::ObservedSubset
    );
}

#[test]
fn unresolved_repair_predecessor_keeps_known_incident_recovery_interval() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "task",
        "first",
        ("test", 0, None),
        false,
        false,
        10_000,
    );
    recovery_attempt(&mut input, "task", "fix", None, "completed", 11_000);
    recovery_phase(
        &mut input,
        "task",
        "retry",
        ("test", 5, Some("fix")),
        true,
        false,
        12_000,
    );
    recovery_criteria(&mut input, "task", 13_000);
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        report.incidents()[0].status(),
        RecoveryStatus::RecoveryLinkUnknown
    );
    assert_eq!(
        (report.recovered(), report.unrecovered(), report.unknown()),
        (0, 0, 1)
    );
    assert_eq!(report.result().state(), MetricState::Interval);
    assert_eq!(report.result().denominator(), Some(1));
    assert_eq!(report.result().missing_count(), 1);
    assert_eq!(report.result().bounds(), (Some(0.0), Some(1.0)));
    assert_eq!(report.result().value(), None);
    assert!(report
        .catalog()
        .result()
        .limitations()
        .iter()
        .any(|s| s.starts_with("repair-predecessor-unknown:")));
}

#[test]
fn unlinked_phase_success_with_later_task_pass_keeps_interval_among_other_tasks() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "unlinked",
        "first",
        ("test", 0, None),
        false,
        false,
        10_000,
    );
    recovery_phase(
        &mut input,
        "unlinked",
        "other",
        ("test", 0, None),
        true,
        false,
        11_000,
    );
    recovery_criteria(&mut input, "unlinked", 12_000);
    recovery_phase(
        &mut input,
        "linked",
        "failed",
        ("test", 0, None),
        false,
        false,
        13_000,
    );
    recovery_attempt(&mut input, "linked", "fix", None, "completed", 14_000);
    recovery_phase(
        &mut input,
        "linked",
        "passed",
        ("test", 1, Some("fix")),
        true,
        false,
        15_000,
    );
    recovery_criteria(&mut input, "linked", 16_000);
    recovery_phase(
        &mut input,
        "unrecovered",
        "audit",
        ("audit", 0, None),
        false,
        false,
        17_000,
    );
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (report.recovered(), report.unrecovered(), report.unknown()),
        (1, 1, 1)
    );
    assert_eq!(report.result().state(), MetricState::Interval);
    assert_eq!(
        (report.result().numerator(), report.result().denominator()),
        (Some(1), Some(3))
    );
    assert_eq!(report.result().bounds(), (Some(1.0 / 3.0), Some(2.0 / 3.0)));
    assert_eq!(report.result().value(), None);
    assert_eq!(
        report
            .incidents()
            .iter()
            .find(|i| i.task_id() == Some("unlinked"))
            .unwrap()
            .status(),
        RecoveryStatus::RecoveryLinkUnknown
    );
}

#[test]
fn criterion_pass_at_success_terminal_time_does_not_establish_fresh_recovery() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    for parent in [None, Some("first")] {
        let mut input = recovery_input();
        recovery_attempt(&mut input, "task", "first", None, "failed", 10_000);
        recovery_attempt(&mut input, "task", "retry", parent, "completed", 11_000);
        recovery_criteria(&mut input, "task", 11_000);
        let report = failure_recovery(&input, "actual").unwrap();
        assert_eq!(report.incidents()[0].status(), RecoveryStatus::Unrecovered);
        assert_eq!(report.recovered(), 0);
        assert_eq!(report.unknown(), 0);
    }
}

#[test]
fn parent_attempt_names_in_other_operations_do_not_link() {
    use pipeline::report::incident_catalog;
    let mut input = recovery_input();
    recovery_attempt(&mut input, "one", "first", None, "failed", 10_000);
    recovery_attempt(&mut input, "two", "retry", Some("first"), "failed", 11_000);
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(catalog.incidents().len(), 2);
    assert_ne!(
        catalog.resolve("run", "attempt-first"),
        catalog.resolve("run", "attempt-retry")
    );
    assert_eq!(
        catalog.failure_recovery().result().state(),
        MetricState::ObservedSubset
    );
}

#[test]
fn a_linked_fix_cannot_claim_an_explicitly_unlinked_criterion_pass() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "first", None, "failed", 10_000);
    recovery_attempt(
        &mut input,
        "task",
        "linked-fix",
        Some("first"),
        "completed",
        11_000,
    );
    recovery_attempt(
        &mut input,
        "task",
        "other-success",
        None,
        "completed",
        12_000,
    );
    recovery_criteria(&mut input, "task", 13_000);
    let result = &mut input.evidence.last_mut().unwrap().1;
    result.attempt_id = Some("other-success".into());
    result.operation_id = "task".into();
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        report.incidents()[0].status(),
        RecoveryStatus::RecoveryLinkUnknown
    );
    assert_eq!(report.result().bounds(), (Some(0.0), Some(1.0)));
}

#[test]
fn missing_verdict_and_unknown_phase_versions_remain_unknown() {
    use pipeline::report::{incident_catalog, AttemptOutcome};
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "task",
        "missing-verdict",
        ("test", 0, None),
        false,
        false,
        10_000,
    );
    input.evidence.last_mut().unwrap().1.content["test_verdict"] = serde_json::Value::Null;
    recovery_phase(
        &mut input,
        "other",
        "future-version",
        ("audit", 0, None),
        false,
        false,
        11_000,
    );
    input.evidence.last_mut().unwrap().1.source_version = "99".into();
    recovery_attempt(
        &mut input,
        "unknown",
        "unknown-state",
        None,
        "unknown",
        12_000,
    );
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert!(catalog.incidents().is_empty());
    assert!(catalog
        .attempts()
        .iter()
        .all(|a| a.outcome() == AttemptOutcome::Unknown));
    assert_eq!(
        catalog.failure_recovery().result().state(),
        MetricState::ObservedSubset
    );
    assert_eq!(catalog.failure_recovery().result().missing_count(), 3);
}

#[test]
fn control_failures_and_context_completions_do_not_change_run_recovery() {
    use pipeline::report::{failure_recovery, EvidenceMembership};
    let mut input = recovery_input();
    recovery_record(
        &mut input,
        "interrupted",
        "interrupted",
        "operation-interrupted",
        (None, None, "pipeline"),
        10_000,
        serde_json::json!({"status":"interrupted"}),
    );
    recovery_record(
        &mut input,
        "history-completed",
        "history-op",
        "operation-end",
        (None, None, "pipeline"),
        11_000,
        serde_json::json!({"status":"completed"}),
    );
    let (source, record) = input.evidence.last_mut().unwrap();
    source.scope = "history".into();
    source.membership = EvidenceMembership::Context;
    record.run_id = "history".into();
    recovery_attempt(
        &mut input,
        "control",
        "control-first",
        None,
        "failed",
        12_000,
    );
    input.evidence.last_mut().unwrap().1.content["population"] = serde_json::json!("control");
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (
            report.recovered(),
            report.unrecovered(),
            report.result().denominator()
        ),
        (0, 1, Some(1))
    );
    assert_eq!(
        failure_recovery(&input, "control")
            .unwrap()
            .result()
            .denominator(),
        Some(1)
    );
}

fn recovery_record(
    input: &mut pipeline::report::MetricInput,
    event: &str,
    operation: &str,
    kind: &str,
    attribution: (Option<&str>, Option<&str>, &str),
    time: u64,
    content: serde_json::Value,
) {
    let (task, attempt, phase) = attribution;
    let record = pipeline::report::EvidenceRecord {
        schema_version: 1,
        event_id: event.into(),
        operation_id: operation.into(),
        run_id: "run".into(),
        plan_generation: None,
        task_id: task.map(str::to_owned),
        attempt_id: attempt.map(str::to_owned),
        parent_attempt_id: None,
        phase: phase.into(),
        source_kind: kind.into(),
        source_version: "1".into(),
        recorded_at_unix_ms: time,
        content_hash: pipeline::usage::digest_bytes(&serde_json::to_vec(&content).unwrap()),
        content,
    };
    input.evidence.push((
        pipeline::report::ScopedEvidence {
            scope: "run".into(),
            event_id: event.into(),
            digest: record.content_hash.clone(),
            membership: pipeline::report::EvidenceMembership::Run,
            association_basis: "run-scope".into(),
        },
        record,
    ));
}

fn recovery_attempt(
    input: &mut pipeline::report::MetricInput,
    task: &str,
    attempt: &str,
    parent: Option<&str>,
    state: &str,
    time: u64,
) {
    recovery_record(
        input,
        &format!("attempt-{attempt}"),
        task,
        "attempt",
        (Some(task), Some(attempt), "implement"),
        time,
        serde_json::json!({"executor_terminal_state":state}),
    );
    input.evidence.last_mut().unwrap().1.parent_attempt_id = parent.map(str::to_owned);
}

fn recovery_phase(
    input: &mut pipeline::report::MetricInput,
    task: &str,
    attempt: &str,
    repair: (&str, u64, Option<&str>),
    pass: bool,
    regression: bool,
    time: u64,
) {
    let (phase, round, fix) = repair;
    recovery_record(
        input,
        &format!("phase-{attempt}"),
        attempt,
        "phase",
        (Some(task), Some(attempt), phase),
        time,
        serde_json::json!({"test_verdict":if pass {"PASS"} else {"FAIL"},
            "pipeline_evidence":{"schema_version":1,"attempt_id":attempt,"task_id":task,
                "repair_round":round,"implement_fix_attempt_id":fix,"executor_terminal_state":"completed",
                "security_gate":"pass","gates":[{"outcome":if pass {"pass"} else {"fail"},
                    "findings":if regression {serde_json::json!([{"origin":"fix-regression"}])} else {serde_json::json!([])}}]}}),
    );
}

fn recovery_criteria(input: &mut pipeline::report::MetricInput, task: &str, time: u64) {
    use pipeline::report::{
        ArtifactSnapshot, ArtifactValidity, CriterionBinding, CriterionMapping,
    };
    let mut payload = criterion_payload(task);
    payload.mappings.insert(CriterionMapping {
        task_id: task.into(),
        tp_id: "behavior".into(),
        gate_id: "verification".into(),
    });
    let snapshot = ArtifactSnapshot {
        entries: Default::default(),
    };
    let raw = b"fresh evidence".to_vec();
    let binding = CriterionBinding {
        criterion_id: task.into(),
        spec_sha256: payload.spec_sha256().unwrap(),
        membership_sha256: "membership".into(),
        artifact_set_sha256: pipeline::usage::digest_bytes(b"[]"),
        artifact_snapshot_sha256: snapshot.digest(),
    };
    let binding_hash = pipeline::usage::digest_bytes(&serde_json::to_vec(&binding).unwrap());
    let contract = serde_json::json!({"schema_version":1,"criteria":{task:payload}});
    let digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&contract).unwrap());
    recovery_record(
        input,
        &format!("manifest-{task}"),
        "membership",
        "criterion-manifest",
        (None, None, "run"),
        1,
        serde_json::json!({"contract":contract,"membership_sha256":digest}),
    );
    recovery_record(
        input,
        &format!("membership-{task}"),
        "membership",
        "criterion-membership",
        (None, None, "run"),
        1,
        serde_json::json!({"bindings":[binding],"mappings":[{"criterion_id":task,"task_id":task,"tp_id":"behavior","gate_id":"verification"}]}),
    );
    recovery_record(
        input,
        &format!("criterion-begin-{task}"),
        &format!("criterion-{task}"),
        "operation-begin",
        (Some(task), None, "test"),
        1,
        serde_json::json!({"sequence":time}),
    );
    recovery_record(
        input,
        &format!("criterion-pass-{task}"),
        &format!("criterion-{task}"),
        "test",
        (Some(task), None, "test"),
        time,
        serde_json::json!({"raw_bytes":raw,"criterion_results":[{"criterion_id":task,"task_id":task,"tp_id":"behavior",
            "gate_id":"verification","source_kind":"test","outcome":"pass","evidence":["proof"],"binding_sha256":binding_hash,
            "artifact_validity":ArtifactValidity::new(snapshot,&raw)}]}),
    );
}

#[test]
fn recovery_counts_incidents_once_and_ignores_unsupported_intervention_fields() {
    use pipeline::report::{failure_recovery, Intervention, MetricState};
    let mut input = recovery_input();
    for task in ["automatic", "assisted", "unrecovered", "abandoned"] {
        recovery_phase(
            &mut input,
            task,
            &format!("{task}-first"),
            ("test", 0, None),
            false,
            false,
            10_000,
        );
        input.intervals.push(pipeline::usage::ElapsedInterval {
            attempt_id: format!("{task}-first"),
            start_unix_ms: 9_000,
            end_unix_ms: 10_000,
            clock: pipeline::usage::ClockDomain::Controller,
        });
    }
    for task in ["automatic", "assisted"] {
        let retries = if task == "automatic" { 3 } else { 1 };
        for round in 1..=retries {
            let id = format!("{task}-retry-{round}");
            recovery_phase(
                &mut input,
                task,
                &id,
                ("test", round, None),
                round == retries,
                false,
                10_000 + round * 1_000,
            );
        }
        recovery_criteria(&mut input, task, 20_000);
    }
    let baseline = failure_recovery(&input, "actual").unwrap();
    assert_eq!(baseline.catalog().attempts().len(), 8);
    for disposition in [
        None,
        Some("automatic"),
        Some("auto-recovered"),
        Some("assisted"),
        Some("human-assisted"),
        Some("owner-assisted"),
        Some("abandoned"),
    ] {
        for reference in ["canonical", "alias", "attempt", "operation"] {
            let mut candidate = input.clone();
            if let Some(disposition) = disposition {
                for task in ["automatic", "assisted", "unrecovered", "abandoned"] {
                    let first = format!("{task}-first");
                    let mut content = serde_json::json!({
                        "disposition": disposition,
                        "owner_wait_ms": if task == "assisted" { 5_000 } else { 0 },
                    });
                    match reference {
                        "canonical" => content["incident_id"] = first.clone().into(),
                        "alias" => content["incident_id"] = format!("phase-{first}").into(),
                        "attempt" => content["attempt_id"] = first.clone().into(),
                        _ => (),
                    }
                    recovery_record(
                        &mut candidate,
                        &format!("closeout-{task}"),
                        &first,
                        "closeout",
                        (Some(task), None, "closeout"),
                        21_000,
                        content,
                    );
                }
            }
            let saved = candidate.evidence.clone();
            let report = failure_recovery(&candidate, "actual").unwrap();
            assert_eq!(candidate.evidence, saved);
            assert_eq!(
                (
                    report.recovered(),
                    report.automatic(),
                    report.assisted(),
                    report.unrecovered(),
                    report.abandoned(),
                    report.unknown(),
                    report.unknown_intervention(),
                ),
                (2, 0, 0, 2, 0, 0, 4)
            );
            assert_eq!(report.result().state(), MetricState::Complete);
            assert_eq!(
                (
                    report.result().numerator(),
                    report.result().denominator(),
                    report.result().value(),
                ),
                (Some(2), Some(4), Some(0.5))
            );
            let automatic = report.automatic_recovery();
            assert_eq!(automatic.state(), MetricState::Interval);
            assert_eq!(automatic.numerator(), Some(0));
            assert_eq!(automatic.denominator(), Some(4));
            assert_eq!(automatic.missing_count(), 2);
            assert_eq!(automatic.bounds(), (Some(0.0), Some(0.5)));
            assert_eq!(automatic.value(), None);
            assert_eq!(report.durations_ms(), baseline.durations_ms());
            for (incident, original) in report.incidents().iter().zip(baseline.incidents()) {
                assert_eq!(incident.identity(), original.identity());
                assert_eq!(incident.status(), original.status());
                assert_eq!(incident.execution_ms(), original.execution_ms());
                assert_eq!(incident.waiting_ms(), original.waiting_ms());
                assert_eq!(incident.intervention(), Intervention::Unknown);
                assert_eq!(incident.owner_wait_ms(), None);
                for limitation in [
                    "intervention-unknown",
                    "intervention-source-unavailable",
                    "owner-wait-source-unavailable",
                ] {
                    assert!(incident.limitations().iter().any(|s| s == limitation));
                    assert!(report
                        .result()
                        .limitations()
                        .iter()
                        .any(|s| s == limitation));
                    assert!(automatic.limitations().iter().any(|s| s == limitation));
                }
                if disposition.is_some() {
                    assert!(incident.sources().iter().any(|s| {
                        s.event_id == format!("closeout-{}", incident.task_id().unwrap())
                    }));
                }
            }
            assert_eq!(report.catalog().failure_recovery(), report);
        }
    }
}

#[test]
fn completed_failed_verdicts_merge_test_and_audit_through_saved_fix_rounds() {
    use pipeline::report::{failure_recovery, AttemptOutcome};
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "joined",
        "test-first",
        ("test", 0, None),
        false,
        false,
        10_000,
    );
    recovery_phase(
        &mut input,
        "joined",
        "audit-first",
        ("audit", 0, None),
        false,
        false,
        11_000,
    );
    recovery_attempt(&mut input, "joined", "fix", None, "completed", 12_000);
    recovery_phase(
        &mut input,
        "joined",
        "test-retry",
        ("test", 1, Some("fix")),
        true,
        false,
        13_000,
    );
    recovery_phase(
        &mut input,
        "joined",
        "audit-retry",
        ("audit", 1, Some("fix")),
        true,
        false,
        14_000,
    );
    recovery_phase(
        &mut input,
        "other",
        "audit-other",
        ("audit", 0, None),
        false,
        false,
        12_000,
    );
    recovery_record(
        &mut input,
        "gate-fail",
        "finalize",
        "gate",
        (None, None, "finalize"),
        13_000,
        serde_json::json!({"status":"fail"}),
    );
    recovery_criteria(&mut input, "joined", 15_000);
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!((report.recovered(), report.unrecovered()), (1, 1));
    assert_eq!(report.result().value(), Some(0.5));
    assert_eq!(
        report
            .catalog()
            .resolve("run", "phase-audit-first")
            .unwrap()
            .incident_id(),
        "test-first"
    );
    assert_eq!(
        report
            .catalog()
            .attempts()
            .iter()
            .find(|a| a.attempt_id() == "test-first")
            .unwrap()
            .outcome(),
        AttemptOutcome::Failed
    );
}

#[test]
fn unknown_root_causes_and_missing_intervention_do_not_imply_automatic_recovery() {
    use pipeline::report::{failure_recovery, Intervention};
    let mut input = recovery_input();
    for task in ["one", "two"] {
        recovery_attempt(
            &mut input,
            task,
            &format!("{task}-failed"),
            None,
            "failed",
            10_000,
        );
        input.evidence.last_mut().unwrap().1.content["error"] = serde_json::json!("same error");
    }
    recovery_attempt(
        &mut input,
        "one",
        "one-success",
        Some("one-failed"),
        "completed",
        11_000,
    );
    recovery_criteria(&mut input, "one", 12_000);
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (
            report.recovered(),
            report.unrecovered(),
            report.automatic(),
            report.unknown_intervention()
        ),
        (1, 1, 0, 2)
    );
    assert_eq!(report.automatic_recovery().state(), MetricState::Interval);
    for incident in report.incidents() {
        assert_eq!(incident.intervention(), Intervention::Unknown);
        assert!(incident
            .limitations()
            .iter()
            .any(|l| l == "root-cause-association-unknown"));
    }
}

#[test]
fn unlinked_success_is_an_unknown_recovery_association() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "failure", None, "failed", 10_000);
    recovery_attempt(
        &mut input,
        "task",
        "unlinked-success",
        None,
        "completed",
        11_000,
    );
    recovery_criteria(&mut input, "task", 12_000);
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (report.recovered(), report.unrecovered(), report.unknown()),
        (0, 0, 1)
    );
    assert_eq!(report.result().state(), MetricState::Interval);
    assert_eq!(report.result().bounds(), (Some(0.0), Some(1.0)));
    assert_eq!(
        report.incidents()[0].status(),
        RecoveryStatus::RecoveryLinkUnknown
    );
    assert_eq!(report.incidents()[0].waiting_ms(), None);
}

#[test]
fn interrupted_operations_recover_only_with_later_same_run_and_phase_completion() {
    use pipeline::report::failure_recovery;
    let mut input = recovery_input();
    recovery_record(
        &mut input,
        "interrupted-end",
        "interrupted",
        "operation-interrupted",
        (None, None, "pipeline"),
        10_000,
        serde_json::json!({"status":"interrupted"}),
    );
    recovery_record(
        &mut input,
        "wrong-phase",
        "wrong-phase",
        "operation-end",
        (None, None, "finalize"),
        11_000,
        serde_json::json!({"status":"completed"}),
    );
    recovery_record(
        &mut input,
        "stopped",
        "stopped",
        "operation-end",
        (None, None, "pipeline"),
        12_000,
        serde_json::json!({"status":"stopped"}),
    );
    recovery_record(
        &mut input,
        "refusal",
        "refusal",
        "verification",
        (None, None, "pipeline"),
        13_000,
        serde_json::json!({"decision":"reject","status":"fail"}),
    );
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!((report.recovered(), report.unrecovered()), (0, 1));
    recovery_record(
        &mut input,
        "completed-end",
        "completed",
        "operation-end",
        (None, None, "pipeline"),
        20_000,
        serde_json::json!({"status":"completed"}),
    );
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(report.recovered(), 1);
    assert_eq!(report.incidents()[0].incident_id(), "interrupted");
    assert_eq!(report.incidents()[0].recovery_duration_ms(), Some(10_000));
}

#[test]
fn recovery_quantiles_exclude_unrecovered_waits_and_keep_execution_separate() {
    use pipeline::report::failure_recovery;
    let mut input = recovery_input();
    for duration in [10_000, 20_000, 40_000] {
        let task = format!("duration-{duration}");
        recovery_attempt(&mut input, &task, &task, None, "failed", 100_000);
        recovery_attempt(
            &mut input,
            &task,
            &format!("{task}-retry"),
            Some(&task),
            "completed",
            101_000,
        );
        recovery_criteria(&mut input, &task, 100_000 + duration);
        input.intervals.push(pipeline::usage::ElapsedInterval {
            attempt_id: task.clone(),
            start_unix_ms: 99_000,
            end_unix_ms: 100_000,
            clock: pipeline::usage::ClockDomain::Controller,
        });
        input.intervals.push(pipeline::usage::ElapsedInterval {
            attempt_id: format!("{task}-retry"),
            start_unix_ms: 100_000,
            end_unix_ms: 101_000,
            clock: pipeline::usage::ClockDomain::Controller,
        });
    }
    recovery_attempt(&mut input, "waiting", "waiting", None, "failed", 100_000);
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(
        (report.sample_count(), report.median_ms(), report.p95_ms()),
        (3, Some(20_000.0), Some(40_000))
    );
    assert_eq!(report.durations_ms(), [10_000, 20_000, 40_000]);
    assert_eq!(
        report
            .incidents()
            .iter()
            .find(|i| i.incident_id() == "waiting")
            .unwrap()
            .waiting_ms(),
        Some(100_000)
    );
    assert_eq!(
        report
            .incidents()
            .iter()
            .find(|i| i.incident_id() == "duration-10000")
            .unwrap()
            .execution_ms(),
        Some(2_000)
    );
}

#[test]
fn audit_fix_regression_starts_a_linked_second_incident() {
    use pipeline::report::incident_catalog;
    let mut input = recovery_input();
    recovery_phase(
        &mut input,
        "task",
        "audit-first",
        ("audit", 0, None),
        false,
        false,
        10_000,
    );
    recovery_phase(
        &mut input,
        "task",
        "audit-regression",
        ("audit", 1, Some("fix")),
        false,
        true,
        11_000,
    );
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(catalog.incidents().len(), 2);
    let regression = catalog
        .incidents()
        .iter()
        .find(|i| i.incident_id() == "audit-regression")
        .unwrap();
    assert_eq!(
        regression.previous_incident().unwrap().incident_id(),
        "audit-first"
    );
    assert_eq!(
        catalog
            .resolve("run", "phase-audit-regression")
            .unwrap()
            .incident_id(),
        "audit-regression"
    );
}

#[test]
fn incident_aliases_preserve_scope_ambiguity_and_reject_cyclic_ancestry() {
    use pipeline::report::{incident_catalog, EvidenceMembership};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "one", "shared", None, "failed", 10_000);
    recovery_attempt(&mut input, "two", "shared", None, "failed", 11_000);
    input.evidence[1].0.event_id = "other-shared".into();
    input.evidence[1].1.event_id = "other-shared".into();
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(catalog.candidates("run", "shared").len(), 2);
    assert!(catalog.resolve("run", "shared").is_none());
    input.evidence[1].0.scope = "history".into();
    input.evidence[1].0.membership = EvidenceMembership::Context;
    input.evidence[1].1.run_id = "history".into();
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert_eq!(
        catalog.resolve("history", "other-shared").unwrap().scope(),
        "history"
    );
    assert_eq!(catalog.failure_recovery().result().denominator(), Some(1));
    recovery_attempt(&mut input, "one", "child", Some("shared"), "failed", 12_000);
    input.evidence[0].1.parent_attempt_id = Some("child".into());
    assert!(incident_catalog(&input, "actual")
        .unwrap_err()
        .to_string()
        .contains("cyclic"));
}

#[test]
fn observation_identity_and_usage_completeness_do_not_supply_terminal_state() {
    use pipeline::report::{incident_catalog, AttemptOutcome};
    let mut input = recovery_input();
    recovery_record(
        &mut input,
        "usage",
        "usage-only",
        "attempt-usage",
        (Some("task"), Some("usage-only"), "implement"),
        10_000,
        serde_json::json!({"completeness":"complete"}),
    );
    let mut observation = dispatch::usage::UsageObservation::new();
    observation.identity.run_id = Some("run".into());
    observation.identity.attempt_id = Some("usage-only".into());
    observation.identity.task_id = Some("task".into());
    observation.identity.phase = Some("implement".into());
    observation.identity.parent_session_id = Some("unrelated-session".into());
    input.observations.push(pipeline::usage::ObservationRecord {
        observation_id: "usage-observation".into(),
        observation,
    });
    let catalog = incident_catalog(&input, "actual").unwrap();
    assert!(catalog.incidents().is_empty());
    assert_eq!(catalog.attempts()[0].outcome(), AttemptOutcome::Unknown);
    assert_eq!(
        catalog.attempts()[0].observation_ids(),
        ["usage-observation"]
    );
    assert_eq!(
        catalog.failure_recovery().result().state(),
        MetricState::ObservedSubset
    );
}

#[test]
fn missing_or_superseded_criteria_cannot_prove_recovery_and_future_records_are_excluded() {
    use pipeline::report::{failure_recovery, RecoveryStatus};
    let mut input = recovery_input();
    recovery_attempt(&mut input, "task", "first", None, "failed", 10_000);
    recovery_attempt(
        &mut input,
        "task",
        "retry",
        Some("first"),
        "completed",
        11_000,
    );
    assert_eq!(failure_recovery(&input, "actual").unwrap().recovered(), 0);
    recovery_criteria(&mut input, "task", 12_000);
    input.evidence.last_mut().unwrap().1.content["criterion_results"][0]["artifact_validity"]
        ["superseded"] = serde_json::json!(true);
    assert_eq!(failure_recovery(&input, "actual").unwrap().recovered(), 0);
    input.evidence.last_mut().unwrap().1.content["criterion_results"][0]["artifact_validity"]
        ["superseded"] = serde_json::json!(false);
    input.cutoff_unix_ms = 11_500;
    let report = failure_recovery(&input, "actual").unwrap();
    assert_eq!(report.incidents()[0].status(), RecoveryStatus::Unrecovered);
    assert!(report
        .result()
        .limitations()
        .iter()
        .any(|s| s.contains("post-cutoff")));
    input.cutoff_unix_ms = 20_000;
    assert_eq!(failure_recovery(&input, "actual").unwrap().recovered(), 1);
}

fn result(
    scope: &str,
    numerator: Option<u64>,
    denominator: Option<u64>,
    state: MetricState,
) -> MetricResult {
    MetricResult {
        metric_version: "1".into(),
        scope: scope.into(),
        population: "actual".into(),
        state,
        numerator,
        denominator,
        value: numerator
            .zip(denominator)
            .and_then(|(n, d)| (d != 0).then_some(n as f64 / d as f64)),
        lower_bound: None,
        upper_bound: None,
        decimal_total: None,
        decimal_lower_bound: None,
        unit: "ratio".into(),
        cutoff_unix_ms: 1,
        source_ids: vec![],
        missing_count: 0,
        coverage: pipeline::report::MetricCoverage {
            decidable: denominator.unwrap_or(0),
            expected: denominator,
        },
        limitations: vec![],
    }
}

#[test]
fn aggregate_sums_complete_pairs_and_retains_unknown_runs() {
    let aggregate = aggregate_runs(&[
        result("a", Some(1), Some(2), MetricState::Complete),
        result("b", Some(1), Some(4), MetricState::Complete),
        result("c", Some(1), None, MetricState::Unavailable),
    ]);
    let total = aggregate.combined.unwrap();
    assert_eq!((total.numerator, total.denominator), (Some(2), Some(6)));
    assert_eq!(total.value, Some(2.0 / 6.0));
    assert_eq!(aggregate.separate.len(), 1);
}

#[test]
fn ratio_states_preserve_missingness_and_bounds() {
    let mut value = result("a", None, None, MetricState::Unavailable);
    value.set_ratio(2, Some(4), 1);
    assert_eq!(value.state, MetricState::Interval);
    assert_eq!(
        (value.lower_bound, value.upper_bound, value.value),
        (Some(0.5), Some(0.75), None)
    );
    let mut value = MetricResult::new("1", "a", "actual", "ratio", 1);
    value.set_ratio(0, Some(0), 0);
    assert_eq!(value.state, MetricState::NotApplicable);
    value.set_ratio(0, None, 1);
    assert_eq!(value.state, MetricState::Unavailable);
    value.set_ratio(4, Some(3), 0);
    assert_eq!(value.state, MetricState::IntegrityFailure);
    assert_eq!(value.value, None);
}

#[test]
fn aggregate_does_not_mix_control_or_duplicate_runs() {
    let actual = result("a", Some(1), Some(2), MetricState::Complete);
    let mut control = result("b", Some(1), Some(1), MetricState::Complete);
    control.population = "control".into();
    let aggregate = aggregate_runs(&[actual.clone(), actual, control]);
    assert_eq!(aggregate.combined.unwrap().denominator, Some(2));
    assert_eq!(aggregate.separate.len(), 2);
}

#[test]
fn all_six_states_have_stable_names_and_zero_is_not_unknown() {
    for (state, name) in [
        (MetricState::Complete, "complete"),
        (MetricState::Interval, "interval"),
        (MetricState::ObservedSubset, "observed-subset"),
        (MetricState::Unavailable, "unavailable"),
        (MetricState::NotApplicable, "not-applicable"),
        (MetricState::IntegrityFailure, "integrity-failure"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), name);
    }
    let mut metric = result("run", None, None, MetricState::Unavailable);
    metric.set_ratio(1, Some(0), 0);
    assert_eq!(metric.state, MetricState::IntegrityFailure);
    metric.set_ratio(0, Some(0), 1);
    assert_eq!(metric.state, MetricState::IntegrityFailure);
    let mut metric = MetricResult::new("1", "run", "actual", "ratio", 1);
    metric.set_ratio(0, None, 1);
    assert_eq!(metric.coverage.expected, None);
    let mut metric = MetricResult::new("1", "run", "actual", "ratio", 1);
    metric.set_ratio(1, Some(4), 2);
    assert_eq!(metric.coverage.decidable, 2);
    assert_eq!(metric.coverage.expected, Some(4));
    assert_eq!(
        (metric.lower_bound, metric.upper_bound),
        (Some(0.25), Some(0.75))
    );
}

#[test]
fn aggregate_is_order_independent_and_uses_one_revision_per_run() {
    let mut old = result("a", Some(1), Some(2), MetricState::Complete);
    old.cutoff_unix_ms = 1;
    let mut recent = result("a", Some(2), Some(2), MetricState::Complete);
    recent.cutoff_unix_ms = 2;
    let other = result("b", Some(1), Some(4), MetricState::Complete);
    let forward = aggregate_runs(&[old.clone(), recent.clone(), other.clone()]);
    let reverse = aggregate_runs(&[other, recent, old]);
    assert_eq!(forward, reverse);
    let total = forward.combined.unwrap();
    assert_eq!(
        (total.numerator, total.denominator, total.value),
        (Some(3), Some(6), Some(0.5))
    );
}

#[test]
fn unknown_latest_revision_cannot_be_replaced_by_older_complete_rate() {
    let old = result("a", Some(1), Some(2), MetricState::Complete);
    let mut latest = result("a", Some(1), None, MetricState::Unavailable);
    latest.cutoff_unix_ms = 2;
    let aggregate = aggregate_runs(&[old, latest]);
    assert!(aggregate.combined.is_none());
    assert_eq!(aggregate.separate.len(), 2);
}

#[test]
fn conflicting_results_at_one_cutoff_cannot_supply_an_aggregate() {
    let first = result("a", Some(1), Some(2), MetricState::Complete);
    let second = result("a", Some(2), Some(2), MetricState::Complete);
    let mut previous = None;
    for inputs in [[first.clone(), second.clone()], [second, first]] {
        let aggregate = aggregate_runs(&inputs);
        assert!(aggregate.combined.is_none());
        assert_eq!(aggregate.separate[0].state, MetricState::IntegrityFailure);
        assert_eq!(aggregate.separate[0].value, None);
        if let Some(prior) = previous {
            assert_eq!(aggregate, prior);
        }
        previous = Some(aggregate);
    }
}

#[test]
fn aggregates_preserve_intervals_and_propagate_integrity_failures() {
    let exact = result("a", Some(1), Some(2), MetricState::Complete);
    let mut interval = result("b", None, None, MetricState::Unavailable);
    interval.set_ratio(1, Some(2), 1);
    let failure = result("c", None, None, MetricState::IntegrityFailure);
    let aggregate = aggregate_runs(&[exact, interval.clone(), failure]);
    let combined = aggregate.combined.unwrap();
    assert_eq!(combined.state, MetricState::IntegrityFailure);
    assert_eq!(combined.value, None);
    assert_eq!(aggregate.separate[0], interval);
    let huge = result("a", Some(u64::MAX), Some(u64::MAX), MetricState::Complete);
    let overflow = aggregate_runs(&[huge, result("b", Some(1), Some(2), MetricState::Complete)]);
    assert_eq!(overflow.separate.len(), 1);
    assert_eq!(overflow.combined.unwrap().denominator, Some(u64::MAX));
}

fn publish_record(store: &pipeline::report::EvidenceStore, id: &str, content: serde_json::Value) {
    publish_kind(
        store,
        id,
        &format!("operation-{id}"),
        "criterion_result",
        content,
    );
}

#[test]
fn receipt_rejection_keeps_overlap_and_consumer_eligibility_separate() {
    use pipeline::report::{
        freeze_inputs,
        metrics::{receipt_rejection, ReceiptEligibility, ReceiptValidity},
        EvidenceStore, MetricInput,
    };
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    for index in 0..9 {
        let operation = format!("receipt-{index}");
        let consumer = if index < 4 {
            "format-repair"
        } else if index == 8 {
            "entry-preflight"
        } else {
            "doctor"
        };
        publish_kind(
            &store,
            &format!("expected-{index}"),
            &operation,
            "verification-expected",
            json!({"consumer":consumer}),
        );
        let stale = index < 4;
        let malformed = index == 7;
        let verdict = if index == 8 { "fail" } else { "pass" };
        let decision = if matches!(index, 3 | 5 | 6) {
            "accept"
        } else {
            "reject"
        };
        let envelope = json!({"binding_scope":"standalone","execution_binding_sha256":"hash","executable_path":"path","executable_sha256":"hash","plan_scope":null,"coordinator_path":null});
        let mut actual = envelope.clone();
        if index == 0 {
            actual["executable_sha256"] = json!("different");
        }
        publish_kind(
            &store,
            &format!("result-{index}"),
            &operation,
            "verification",
            json!({
                "expected":{"binding_scope":"standalone"}, "expected_envelope":envelope, "actual":actual,
                "parse_result":{"status":if malformed {"fail"} else {"pass"}},
                "envelope_verification":{"status":if index < 4 {"fail"} else {"pass"}},
                "freshness":{"conditions":{"expiration":{"status":if stale {"fail"} else {"unknown"},"reason":"receipt-has-no-expiration"},"prompt_sha256":{"status":"unknown","reason":"receipt-has-no-prompt-hash"},"receipt_verdict":{"status":verdict}}},
                "consumption_eligible":decision == "accept", "decision":decision
            }),
        );
    }
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let report = receipt_rejection(&input, "actual");
    assert_eq!((report.blocked(), report.invalid_opportunities()), (3, 4));
    assert_eq!(report.stale_opportunities(), 4);
    assert_eq!(report.binding_mismatch_opportunities(), 1);
    assert_eq!((report.falsely_refused(), report.eligible()), (1, 3));
    assert_eq!(report.result().denominator(), None);
    let overlap = &report.observations()[0];
    assert_eq!(overlap.validity(), ReceiptValidity::Stale);
    assert!(overlap.stale() && overlap.binding_mismatch());
    assert_eq!(
        report.observations()[7].validity(),
        ReceiptValidity::Malformed
    );
    assert_eq!(report.observations()[8].validity(), ReceiptValidity::Valid);
    assert_eq!(
        report.observations()[8].eligibility(),
        ReceiptEligibility::Ineligible
    );
}

#[test]
fn receipt_metrics_preserve_saved_reference_gaps_and_existing_missing_counts() {
    use pipeline::report::{
        freeze_inputs, metrics::receipt_rejection, EvidenceStore, MetricInput, MissingReference,
    };
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    publish_kind(
        &store,
        "expected",
        "operation",
        "verification-expected",
        json!({"consumer":"entry-preflight"}),
    );
    let mut input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let baseline = receipt_rejection(&input, "actual");
    input.missing_references.push(MissingReference {
        source_scope: "run-scope".into(),
        source_id: "source-id".into(),
        reference: "missing-id".into(),
        reason: "evidence-unavailable".into(),
        remedy: "restore-evidence".into(),
    });
    let report = receipt_rejection(&input, "actual");
    for (metric, original) in [
        (report.result(), baseline.result()),
        (report.false_refusal(), baseline.false_refusal()),
        (
            report.classification_coverage(),
            baseline.classification_coverage(),
        ),
    ] {
        assert_eq!(metric.missing_count(), original.missing_count() + 1);
        assert_eq!(metric.denominator(), None);
        assert_eq!(metric.coverage, original.coverage);
        assert!(metric.limitations().iter().any(|entry| {
            serde_json::from_str::<serde_json::Value>(entry).is_ok_and(|value| {
                value
                    == json!({
                        "source_scope":"run-scope", "source_id":"source-id",
                        "reference":"missing-id", "reason":"evidence-unavailable",
                        "remedy":"restore-evidence"
                    })
            })
        }));
    }
    assert_eq!(report.observations(), baseline.observations());
}

fn publish_kind(
    store: &pipeline::report::EvidenceStore,
    id: &str,
    operation: &str,
    kind: &str,
    content: serde_json::Value,
) {
    store
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: id.into(),
            operation_id: operation.into(),
            run_id: "run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "test".into(),
            source_kind: kind.into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: "hash".into(),
            content,
        })
        .unwrap();
}

#[test]
fn saved_transition_outcomes_preserve_unresolved_and_refused_failures() {
    use pipeline::report::{freeze_inputs, metrics::state_consistency, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let ids = [
        "inv-authorization-binding",
        "inv-allowed-edge",
        "inv-completed-evidence",
        "inv-single-custody",
        "inv-terminal-quiescence",
    ];
    for (index, statuses, after, outcome) in [
        (
            0,
            [
                "not-evaluated",
                "pass",
                "not-evaluated",
                "not-evaluated",
                "not-evaluated",
            ],
            true,
            "completed",
        ),
        (
            1,
            ["pass", "pass", "pass", "pass", "pass"],
            true,
            "completed",
        ),
        (2, ["pass", "fail", "pass", "pass", "pass"], true, "refused"),
        (
            3,
            ["pass", "pass", "pass", "pass", "pass"],
            false,
            "completed",
        ),
    ] {
        let invariants: serde_json::Map<String, serde_json::Value> = ids
            .iter()
            .zip(statuses)
            .map(|(id, status)| {
                (
                    (*id).into(),
                    serde_json::json!({"status":status,"reason":"boundary-check-not-run"}),
                )
            })
            .collect();
        publish_kind(
            &store,
            &format!("event-{index}"),
            &format!("operation-{index}"),
            "transition",
            serde_json::json!({"before":{"revision":1},"after":if after {serde_json::json!({"revision":1})} else {serde_json::Value::Null},"detail":{"outcome":outcome},"invariants":invariants}),
        );
    }
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let report = state_consistency(&input, "actual");
    assert_eq!(
        (
            report.observed(),
            report.consistent(),
            report.inconsistent(),
            report.unresolved(),
            report.decidable()
        ),
        (4, 2, 1, 1, 3)
    );
    assert_eq!(report.blocked_illegal(), 1);
    assert_eq!((report.pre_post_observed(), report.known_illegal()), (3, 1));
    for (metric, numerator, decidable, missing) in [
        (report.pre_post_coverage(), 3, 3, 1),
        (report.illegal_blocking(), 1, 1, 0),
    ] {
        assert_eq!(metric.state(), MetricState::ObservedSubset);
        assert_eq!(metric.numerator(), Some(numerator));
        assert_eq!(metric.denominator(), None);
        assert_eq!(metric.coverage().decidable(), decidable);
        assert_eq!(metric.coverage().expected(), None);
        assert_eq!(metric.missing_count(), missing);
        assert_eq!((metric.value(), metric.bounds()), (None, (None, None)));
        assert_eq!(metric.sources().len(), 4);
        assert!(!metric.limitations().is_empty());
    }
    assert_eq!(report.invariants()["inv-allowed-edge"].fail(), 1);
    assert_eq!(report.invariants()["inv-single-custody"].not_evaluated(), 1);
    assert_eq!(
        report.invariants()["inv-single-custody"].reasons()["boundary-check-not-run"],
        1
    );
    assert_eq!(report.observations().len(), 4);
    let metric = report.result();
    assert_eq!(metric.state(), MetricState::ObservedSubset);
    assert_eq!(
        (
            metric.numerator(),
            metric.denominator(),
            metric.coverage().decidable(),
            metric.coverage().expected(),
            metric.missing_count()
        ),
        (Some(2), None, 3, None, 1)
    );
    assert_eq!((metric.value(), metric.bounds()), (None, (None, None)));
    assert_eq!(metric.sources().len(), 4);
    assert!(!metric.limitations().is_empty());
}

#[test]
fn incomplete_invariant_outcomes_remain_unresolved_unless_a_fail_is_saved() {
    use pipeline::report::{freeze_inputs, metrics::state_consistency, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    for (event, invariants) in [
        (
            "absent",
            serde_json::json!({"inv-allowed-edge":{"status":"pass"}}),
        ),
        (
            "malformed",
            serde_json::json!({
                "inv-authorization-binding":{"status":"pass"},
                "inv-allowed-edge":{"status":null},
                "inv-completed-evidence":{"status":42},
                "inv-single-custody":"not-evaluated",
                "inv-terminal-quiescence":{"status":"unknown"}
            }),
        ),
        (
            "failed",
            serde_json::json!({"inv-allowed-edge":{"status":"fail"}}),
        ),
        (
            "complete",
            serde_json::json!({
                "inv-authorization-binding":{"status":"not-evaluated"},
                "inv-allowed-edge":{"status":"pass"},
                "inv-completed-evidence":{"status":"not-evaluated"},
                "inv-single-custody":{"status":"not-evaluated"},
                "inv-terminal-quiescence":{"status":"not-evaluated"}
            }),
        ),
    ] {
        publish_kind(
            &store,
            event,
            event,
            "transition",
            serde_json::json!({"before":{}, "after":{}, "detail":{"outcome":"refused"}, "invariants":invariants}),
        );
    }
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let report = state_consistency(&input, "actual");
    assert_eq!(
        (
            report.observed(),
            report.consistent(),
            report.inconsistent(),
            report.unresolved(),
            report.decidable()
        ),
        (4, 1, 1, 2, 2)
    );
    let metric = report.result();
    assert_eq!(
        (
            metric.numerator(),
            metric.denominator(),
            metric.missing_count()
        ),
        (Some(1), None, 2)
    );
    assert_eq!(
        (metric.coverage().decidable(), metric.coverage().expected()),
        (2, None)
    );
    assert_eq!(metric.state(), MetricState::ObservedSubset);
    assert_eq!((metric.value(), metric.bounds()), (None, (None, None)));
    for (event, invariant) in [
        ("absent", "inv-authorization-binding"),
        ("malformed", "inv-allowed-edge"),
        ("malformed", "inv-completed-evidence"),
        ("malformed", "inv-single-custody"),
        ("malformed", "inv-terminal-quiescence"),
    ] {
        assert!(metric
            .limitations()
            .iter()
            .any(|s| s.contains(&format!("event={event}:invariant={invariant}"))));
        assert!(metric
            .sources()
            .iter()
            .any(|source| source.event_id == event));
    }
    assert_eq!(report.invariants()["inv-allowed-edge"].fail(), 1);
}

#[test]
fn illegal_blocking_keeps_missing_decisions_unresolved() {
    use pipeline::report::{freeze_inputs, metrics::state_consistency, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    for (index, detail) in [
        serde_json::json!({}),
        serde_json::json!({"outcome":"completed"}),
    ]
    .into_iter()
    .enumerate()
    {
        publish_kind(
            &store,
            &format!("event-{index}"),
            &format!("operation-{index}"),
            "transition",
            serde_json::json!({"before":{}, "after":{}, "detail":detail, "invariants":{"inv-allowed-edge":{"status":"fail"}}}),
        );
    }
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let report = state_consistency(&input, "actual");
    assert_eq!(
        (
            report.known_illegal(),
            report.blocked_illegal(),
            report.illegal_blocking_unresolved()
        ),
        (2, 0, 1)
    );
    let metric = report.illegal_blocking();
    assert_eq!(
        (
            metric.numerator(),
            metric.denominator(),
            metric.coverage().decidable(),
            metric.missing_count()
        ),
        (Some(0), None, 1, 1)
    );
}

#[test]
fn unevaluated_transition_has_no_decidable_outcome() {
    use pipeline::report::{freeze_inputs, metrics::state_consistency, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let invariants: serde_json::Map<String, serde_json::Value> = [
        "inv-authorization-binding",
        "inv-allowed-edge",
        "inv-completed-evidence",
        "inv-single-custody",
        "inv-terminal-quiescence",
    ]
    .iter()
    .map(|id| {
        (
            (*id).into(),
            serde_json::json!({"status":"not-evaluated","reason":"no-coordinator"}),
        )
    })
    .collect();
    publish_kind(
        &store,
        "event",
        "operation",
        "transition",
        serde_json::json!({"before":null,"after":null,"invariants":invariants}),
    );
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let report = state_consistency(&input, "actual");
    assert_eq!(
        (
            report.observed(),
            report.consistent(),
            report.inconsistent(),
            report.unresolved(),
            report.decidable()
        ),
        (1, 0, 0, 1, 0)
    );
    let metric = report.result();
    assert_eq!(
        (
            metric.state(),
            metric.numerator(),
            metric.denominator(),
            metric.coverage().decidable(),
            metric.coverage().expected(),
            metric.missing_count(),
            metric.value(),
            metric.bounds()
        ),
        (
            MetricState::ObservedSubset,
            Some(0),
            None,
            0,
            None,
            1,
            None,
            (None, None)
        )
    );
}

#[test]
fn frozen_conversion_is_deterministic_and_partitions_actual_and_control() {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    for (id, population, outcome) in [
        ("actual-pass", "actual", "pass"),
        ("actual-fail", "actual", "fail"),
        ("control-pass", "control", "pass"),
    ] {
        publish_record(
            &store,
            id,
            serde_json::json!({"population":population,"outcome":outcome}),
        );
    }
    let frozen = freeze_inputs(dir.path(), "run").unwrap();
    let input = MetricInput::from_frozen(&frozen).unwrap();
    let calculate = |population: &str| {
        let rows: Vec<_> = input.population_records(population).collect();
        let mut metric = result("run", None, None, MetricState::Unavailable);
        metric.population = population.into();
        metric.set_ratio(
            rows.iter()
                .filter(|r| r.content["outcome"] == "pass")
                .count() as u64,
            Some(rows.len() as u64),
            0,
        );
        metric
    };
    assert_eq!(calculate("actual").value, Some(0.5));
    assert_eq!(calculate("control").value, Some(1.0));
    let mut reordered = frozen.clone();
    reordered.records.reverse();
    assert_eq!(MetricInput::from_frozen(&reordered).unwrap(), input);
    reordered.scoped_evidence.reverse();
    assert_eq!(MetricInput::from_frozen(&reordered).unwrap(), input);
    reordered.records[0].content = serde_json::json!("modified");
    assert!(MetricInput::from_frozen(&reordered).is_err());
}

#[test]
fn conversion_keeps_prior_membership_and_failures_without_inventing_coverage() {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    publish_record(
        &store,
        "initial",
        serde_json::json!({"membership":["kept","removed"], "criterion_id":"removed", "outcome":"fail"}),
    );
    publish_record(
        &store,
        "revised",
        serde_json::json!({"membership":["kept"], "producer_coverage":"unknown"}),
    );
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    assert_eq!(input.run_records().count(), 2);
    assert!(input
        .run_records()
        .any(|r| r.content["criterion_id"] == "removed" && r.content["outcome"] == "fail"));
    let mut metric = result("run", None, None, MetricState::Unavailable);
    metric.set_ratio(0, None, 1);
    assert_eq!(metric.state, MetricState::Unavailable);
    assert_eq!(metric.denominator, None);
}

#[test]
fn conversion_deduplicates_usage_and_refuses_conflicting_in_memory_sources() {
    use pipeline::report::{freeze_inputs, MetricInput};
    use pipeline::usage::ObservationRecord;
    let dir = tempfile::tempdir().unwrap();
    let mut frozen = freeze_inputs(dir.path(), "run").unwrap();
    let shared = ObservationRecord {
        observation_id: "shared".into(),
        observation: dispatch::usage::UsageObservation::new(),
    };
    frozen.observations = vec![shared.clone(), shared.clone()];
    assert_eq!(
        MetricInput::from_frozen(&frozen)
            .unwrap()
            .observations
            .len(),
        1
    );
    frozen.observations[1].observation.schema_version = 0;
    assert!(MetricInput::from_frozen(&frozen)
        .unwrap_err()
        .to_string()
        .contains("integrity-failure"));
}

#[test]
fn public_result_api_distinguishes_unknown_zero_interval_and_exact_ratios() {
    let mut metric = MetricResult::new("correctness-v1", "run", "actual", "ratio", 17);
    assert_eq!(metric.state(), MetricState::Unavailable);
    assert_eq!(metric.numerator(), None);
    assert_eq!(metric.denominator(), None);
    assert_eq!(metric.value(), None);
    assert_eq!(metric.bounds(), (None, None));
    assert_eq!(metric.coverage().expected(), None);
    metric.set_ratio(1, Some(4), 0);
    assert_eq!(metric.state(), MetricState::Complete);
    assert_eq!(metric.value(), Some(0.25));
    assert_eq!(metric.numerator(), Some(1));
    assert_eq!(metric.denominator(), Some(4));
    assert_eq!(metric.coverage().decidable(), 4);
    metric.set_ratio(1, Some(4), 2);
    assert_eq!(metric.state(), MetricState::Interval);
    assert_eq!(metric.value(), None);
    assert_eq!(metric.bounds(), (Some(0.25), Some(0.75)));
    assert_eq!(metric.coverage().decidable(), 2);
    metric.set_ratio(1, Some(4), 0);
    assert_eq!(metric.state(), MetricState::Interval);
    assert_eq!(metric.missing_count(), 2);

    let mut zero = MetricResult::new("correctness-v1", "empty", "actual", "ratio", 17);
    zero.set_ratio(0, Some(0), 0);
    assert_eq!(zero.state(), MetricState::NotApplicable);
    assert_eq!(zero.denominator(), Some(0));
    assert!(zero
        .limitations()
        .iter()
        .any(|reason| reason == "zero-denominator"));
    let mut unknown = MetricResult::new("correctness-v1", "legacy", "actual", "ratio", 17);
    unknown.set_ratio(0, None, 0);
    assert_eq!(unknown.state(), MetricState::Unavailable);
    assert_eq!(unknown.denominator(), None);
    assert_eq!(unknown.value(), None);
    unknown.set_ratio(0, Some(0), 0);
    assert_eq!(unknown.state(), MetricState::Unavailable);
    assert_eq!(unknown.denominator(), None);
}

#[test]
fn public_semantic_operations_preserve_subset_and_integrity_constraints() {
    let mut metric = MetricResult::new("v1", "run", "actual", "ratio", 1);
    metric.set_ratio(2, Some(3), 0);
    metric.mark_observed_subset("producer-coverage-unproved");
    metric.set_ratio(2, Some(3), 0);
    assert_eq!(metric.state(), MetricState::ObservedSubset);
    assert_eq!(metric.numerator(), Some(2));
    assert_eq!(metric.denominator(), None);
    assert_eq!(metric.coverage().expected(), None);
    assert_eq!(metric.value(), None);
    assert_eq!(metric.bounds(), (None, None));
    metric.mark_integrity_failure("conflicting-identity");
    metric.set_ratio(1, Some(2), 0);
    metric.mark_observed_subset("missing-producer");
    assert_eq!(metric.state(), MetricState::IntegrityFailure);
    assert_eq!(metric.value(), None);
    assert!(metric
        .limitations()
        .iter()
        .any(|reason| reason == "conflicting-identity"));

    let mut invalid = MetricResult::new("v1", "run", "actual", "ratio", 1);
    invalid.set_ratio(4, Some(3), 0);
    invalid.set_ratio(1, Some(3), 0);
    assert_eq!(invalid.state(), MetricState::IntegrityFailure);
    assert_eq!(invalid.bounds(), (None, None));
}

#[test]
fn partial_money_retains_exact_decimal_totals_and_only_additive_lower_bounds() {
    use rust_decimal::Decimal;
    let amount = Decimal::from_str_exact("9007199254740993.001").unwrap();
    let mut metric = MetricResult::new("provider-charges-v1", "run", "actual", "USD", 1);
    metric.set_observed_total(amount, 2, true);
    assert_eq!(metric.state(), MetricState::ObservedSubset);
    assert_eq!(metric.decimal_total(), Some(amount));
    assert_eq!(metric.decimal_lower_bound(), Some(amount));
    assert_eq!(metric.value(), None);
    assert_eq!(metric.denominator(), None);
    assert_eq!(metric.missing_count(), 2);
    metric.set_ratio(1, Some(3), 0);
    assert_eq!(metric.state(), MetricState::ObservedSubset);
    assert_eq!(metric.decimal_total(), Some(amount));
    assert_eq!(metric.value(), None);
    metric.set_observed_total(amount, 2, false);
    assert_eq!(metric.decimal_lower_bound(), None);
    metric.set_observed_total(-amount, 2, true);
    assert_eq!(metric.decimal_lower_bound(), None);
    metric.mark_integrity_failure("conflicting-charge");
    metric.set_observed_total(amount, 0, true);
    assert_eq!(metric.state(), MetricState::IntegrityFailure);
    assert_eq!(metric.decimal_lower_bound(), None);
    assert_eq!(metric.decimal_total(), Some(amount));
}

#[test]
fn public_aggregate_observation_retains_unknown_and_control_results_separately() {
    let mut first = MetricResult::new("v1", "a", "actual", "ratio", 1);
    first.set_ratio(1, Some(2), 0);
    let mut second = MetricResult::new("v1", "b", "actual", "ratio", 1);
    second.set_ratio(1, Some(4), 0);
    let mut unknown = MetricResult::new("v1", "c", "actual", "ratio", 1);
    unknown.set_ratio(1, None, 0);
    let mut control = MetricResult::new("v1", "d", "control", "ratio", 1);
    control.set_ratio(1, Some(1), 0);
    let inputs = [first, second, unknown, control];
    let aggregate = aggregate_runs(&inputs);
    let total = aggregate.combined().unwrap();
    assert_eq!(total.numerator(), Some(2));
    assert_eq!(total.denominator(), Some(6));
    assert_eq!(total.value(), Some(1.0 / 3.0));
    assert_eq!(aggregate.separate().len(), 2);
    assert!(aggregate
        .separate()
        .iter()
        .any(|result| result.denominator().is_none()));
    assert_eq!(
        aggregate_runs(&inputs.into_iter().rev().collect::<Vec<_>>()),
        aggregate
    );
}

fn criterion_payload(id: &str) -> pipeline::report::CriterionPayload {
    serde_json::from_value(serde_json::json!({
        "schema_version":1,
        "declaration":{"criterion_id":id,"requirements":["behavior"],"gate_id":"verification",
            "pass_condition":"Verified behavior", "source_kind":"test", "target":null,"security":null},
        "test_plans":[],"mappings":[]
    })).unwrap()
}

#[test]
fn correctness_retains_first_results_and_counts_non_test_sources() {
    use pipeline::report::{
        freeze_inputs, metrics::correctness, ArtifactSnapshot, ArtifactValidity, CriterionMapping,
        CriterionSource, EvidenceStore, MetricInput,
    };
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let snapshot = ArtifactSnapshot {
        entries: Default::default(),
    };
    let raw = b"evidence".to_vec();
    let mut criteria = std::collections::BTreeMap::new();
    let mut bindings = Vec::new();
    for (id, source) in [
        ("one", CriterionSource::Test),
        ("two", CriterionSource::OrchestratorCheck),
        ("three", CriterionSource::GoalVerification),
        ("four", CriterionSource::OwnerAcceptance),
    ] {
        let mut payload = criterion_payload(id);
        payload.declaration.source_kind = source;
        payload.mappings.insert(CriterionMapping {
            task_id: id.into(),
            tp_id: "check".into(),
            gate_id: "verification".into(),
        });
        let binding = pipeline::report::CriterionBinding {
            criterion_id: id.into(),
            spec_sha256: payload.spec_sha256().unwrap(),
            membership_sha256: "membership".into(),
            artifact_set_sha256: pipeline::usage::digest_bytes(b"[]"),
            artifact_snapshot_sha256: snapshot.digest(),
        };
        criteria.insert(id.to_string(), payload);
        bindings.push(binding);
    }
    let contract = serde_json::json!({"schema_version":1,"criteria":criteria});
    let digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&contract).unwrap());
    publish_kind(
        &store,
        "manifest",
        "manifest",
        "criterion-manifest",
        serde_json::json!({"contract":contract,"membership_sha256":digest}),
    );
    publish_kind(
        &store,
        "membership",
        "membership",
        "criterion-membership",
        serde_json::json!({"bindings":bindings,"mappings":bindings.iter().map(|b| serde_json::json!({"criterion_id":b.criterion_id,"task_id":b.criterion_id,"tp_id":"check","gate_id":"verification"})).collect::<Vec<_>>()}),
    );
    for (sequence, index, source, outcome, status) in [
        (1, 0, "test", "pass", "pass"),
        (2, 1, "orchestrator-check", "pass", "pass"),
        (3, 2, "goal-verification", "fail", "fail"),
        (4, 2, "goal-verification", "pass", "pass"),
    ] {
        let operation = format!("op-{sequence}");
        publish_kind(
            &store,
            &format!("begin-{sequence}"),
            &operation,
            "operation-begin",
            serde_json::json!({"sequence":sequence}),
        );
        let binding = &bindings[index];
        let hash = pipeline::usage::digest_bytes(&serde_json::to_vec(binding).unwrap());
        let row = serde_json::json!({"criterion_id":binding.criterion_id,"binding_sha256":hash,"task_id":binding.criterion_id,"tp_id":"check","gate_id":"verification","source_kind":source,"outcome":outcome,"evidence":["proof"],"artifact_validity":ArtifactValidity::new(snapshot.clone(), &raw)});
        publish_kind(
            &store,
            &format!("result-{sequence}"),
            &operation,
            source,
            serde_json::json!({"status":status,"result_sequence":1,"raw_bytes":raw,"criterion_results":[row]}),
        );
    }
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let result = correctness(&input, "actual").unwrap();
    assert_eq!(
        (
            result.first_pass().numerator(),
            result.first_pass().denominator()
        ),
        (Some(2), Some(4))
    );
    assert_eq!(
        (
            result.current_pass().numerator(),
            result.current_pass().denominator()
        ),
        (Some(3), Some(4))
    );
    assert_eq!(result.validation_coverage().numerator(), Some(3));
    assert_eq!(result.task_convergence().numerator(), Some(3));
    let hash = pipeline::usage::digest_bytes(&serde_json::to_vec(&bindings[1]).unwrap());
    publish_kind(
        &store,
        "invalidated",
        "op-2",
        "criterion-validity",
        serde_json::json!({"source_event_id":"result-2","criterion_id":"two","binding_sha256":hash,"status":"superseded"}),
    );
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let result = correctness(&input, "actual").unwrap();
    assert_eq!(result.first_pass().numerator(), Some(2));
    assert_eq!(result.current_pass().numerator(), Some(2));
}

fn publish_manifest(store: &pipeline::report::EvidenceStore, id: &str, members: &[&str]) {
    let criteria: std::collections::BTreeMap<_, _> = members
        .iter()
        .map(|id| (id.to_string(), criterion_payload(id)))
        .collect();
    let contract = serde_json::json!({"schema_version":1,"criteria":criteria});
    let digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&contract).unwrap());
    publish_kind(
        store,
        id,
        id,
        "criterion-manifest",
        serde_json::json!({"contract":contract,"membership_sha256":digest}),
    );
}

#[test]
fn frozen_membership_coverage_retains_removed_criteria_without_inventing_opportunities() {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    publish_manifest(&store, "original", &["kept", "removed"]);
    publish_record(
        &store,
        "failure",
        serde_json::json!({"criterion_id":"removed","outcome":"fail"}),
    );
    publish_manifest(&store, "revision", &["kept"]);
    for kind in [
        "verification-expected",
        "verification",
        "transition-expected",
    ] {
        publish_kind(&store, kind, "operation", kind, serde_json::json!({}));
    }
    publish_kind(
        &store,
        "control",
        "control",
        "verification",
        serde_json::json!({"population":"control"}),
    );
    let frozen = freeze_inputs(dir.path(), "run").unwrap();
    let input = MetricInput::from_frozen(&frozen).unwrap();
    assert_eq!(input.criterion_membership("actual").unwrap().len(), 2);
    assert!(input
        .criterion_membership("actual")
        .unwrap()
        .iter()
        .any(|(id, _)| id == "removed"));
    assert!(input
        .population_records("actual")
        .any(|r| r.content["outcome"] == "fail"));
    let coverage = input.population_coverage("actual").unwrap();
    assert_eq!(coverage.decidable(), 2);
    assert_eq!(coverage.expected(), Some(2));
    assert_eq!(
        input.population_coverage("control").unwrap().expected(),
        None
    );
    for kind in ["verification", "transition"] {
        let coverage = input.opportunity_coverage("actual", kind);
        assert_eq!(coverage.decidable(), 1);
        assert_eq!(coverage.expected(), None);
        let mut result = input.metric_result("v1", "actual", "ratio");
        result.set_ratio(0, coverage.expected(), 0);
        assert_eq!(result.denominator(), None);
        assert_eq!(result.state(), MetricState::Unavailable);
        assert!(!result.sources().is_empty());
    }
    let custody = input.opportunity_coverage("actual", "custody");
    assert_eq!(custody.decidable(), 0);
    assert_eq!(custody.expected(), None);
    let mut reordered = frozen.clone();
    reordered.records.reverse();
    reordered.scoped_evidence.reverse();
    let replay = MetricInput::from_frozen(&reordered).unwrap();
    assert_eq!(replay.population_coverage("actual").unwrap(), coverage);
    assert_eq!(
        replay.metric_result("v1", "actual", "ratio"),
        input.metric_result("v1", "actual", "ratio")
    );
}

#[test]
fn legacy_membership_is_an_observed_population_and_bad_manifest_is_integrity_failure() {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let binding = serde_json::json!({"criterion_id":"required", "spec_sha256":"spec", "membership_sha256":"membership",
        "artifact_set_sha256":"artifacts", "artifact_snapshot_sha256":"snapshot"});
    publish_kind(
        &store,
        "membership",
        "operation",
        "criterion-membership",
        serde_json::json!({"bindings":[binding]}),
    );
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    let coverage = input.population_coverage("actual").unwrap();
    assert_eq!(coverage.decidable(), 1);
    assert_eq!(coverage.expected(), None);
    publish_kind(
        &store,
        "bad",
        "operation",
        "criterion-manifest",
        serde_json::json!({"contract":{"schema_version":1,"criteria":{}},"membership_sha256":"incorrect"}),
    );
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    assert!(matches!(
        input.population_coverage("actual"),
        Err(pipeline::report::FreezeError::Integrity(_))
    ));
}

#[test]
fn an_empty_frozen_manifest_proves_zero_population_while_a_capture_gap_does_not() {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    publish_manifest(&store, "empty", &[]);
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    assert_eq!(
        input.population_coverage("actual").unwrap().expected(),
        Some(0)
    );
    std::fs::write(
        dir.path()
            .join("gal/evidence/v1/run/evidence/missing.record.json"),
        b"uncommitted",
    )
    .unwrap();
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    assert_eq!(
        input.population_coverage("actual").unwrap().expected(),
        None
    );
}

#[test]
fn population_coverage_refuses_unsupported_payload_versions_and_mismatched_identities() {
    use pipeline::report::{freeze_inputs, EvidenceStore, MetricInput};
    for (version, id) in [(2, "required"), (1, "other")] {
        let dir = tempfile::tempdir().unwrap();
        let store = EvidenceStore::open(dir.path()).unwrap();
        let mut payload = criterion_payload(id);
        payload.schema_version = version;
        let contract = serde_json::json!({"schema_version":1,"criteria":{"required":payload}});
        let digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&contract).unwrap());
        publish_kind(
            &store,
            "manifest",
            "run",
            "criterion-manifest",
            serde_json::json!({"contract":contract,"membership_sha256":digest}),
        );
        let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
        assert!(matches!(
            input.population_coverage("actual"),
            Err(pipeline::report::FreezeError::Integrity(_))
        ));
    }
}

#[test]
fn context_manifests_and_opportunities_remain_provenance_without_entering_coverage() {
    use pipeline::report::{freeze_inputs, EvidenceMembership, EvidenceStore, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    publish_manifest(&store, "manifest", &["required"]);
    let mut history = store.read("run", "manifest").unwrap();
    history.run_id = "history".into();
    history.operation_id = "historical-operation".into();
    let contract = serde_json::json!({"schema_version":1,"criteria":{"historical":criterion_payload("historical")}});
    let digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&contract).unwrap());
    history.content = serde_json::json!({"contract":contract,"membership_sha256":digest});
    store.publish(&history).unwrap();
    history.event_id = "verification".into();
    history.source_kind = "verification".into();
    history.content = serde_json::json!({});
    store.publish(&history).unwrap();
    publish_record(
        &store,
        "reference",
        serde_json::json!({"evidence_refs":[
        {"scope":"history","evidence_id":"manifest"},
        {"scope":"history","evidence_id":"verification"}]}),
    );
    let input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run").unwrap()).unwrap();
    assert_eq!(input.criterion_membership("actual").unwrap().len(), 1);
    assert_eq!(
        input.population_coverage("actual").unwrap().expected(),
        Some(1)
    );
    assert_eq!(
        input
            .opportunity_coverage("actual", "verification")
            .decidable(),
        0
    );
    let result = input.metric_result("v1", "actual", "ratio");
    assert!(result
        .sources()
        .iter()
        .any(|source| source.membership == EvidenceMembership::Context));
    assert_eq!(result.scope(), "run");
    assert_eq!(result.population(), "actual");
    assert_eq!(result.metric_version(), "v1");
    assert_eq!(result.unit(), "ratio");
}
