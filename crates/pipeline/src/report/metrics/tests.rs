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
