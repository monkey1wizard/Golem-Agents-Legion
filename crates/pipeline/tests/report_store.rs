use pipeline::report::design::{design_effectiveness, CausalEffect, DesignCost, DesignCostBasis};
use pipeline::report::{
    embedded_roster, freeze_inputs, parse_design_roster_version, read_design_roster_version,
    EvidenceRecord, EvidenceStore, MetricInput, MetricState,
};
use pipeline::usage::{Publication, StoreError};
use std::{
    fs,
    sync::{Arc, Barrier},
    thread,
};

fn event(content: &str) -> EvidenceRecord {
    EvidenceRecord {
        schema_version: 1,
        event_id: "event-1".into(),
        operation_id: "operation-1".into(),
        run_id: "run-1".into(),
        plan_generation: None,
        task_id: None,
        attempt_id: None,
        parent_attempt_id: None,
        phase: "planning".into(),
        source_kind: "run".into(),
        source_version: "1".into(),
        recorded_at_unix_ms: 1,
        content_hash: "hash".into(),
        content: serde_json::json!(content),
    }
}

#[test]
fn evidence_is_immutable_and_separate() {
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|value| {
            let store = store.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                store.publish(&event(value))
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Ok(Publication::Published)))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(StoreError::Conflict(_))))
            .count(),
        1
    );
    let winner = store.read("run-1", "event-1").unwrap();
    assert_eq!(store.publish(&winner).unwrap(), Publication::Replayed);
    assert_eq!(store.list_page("run-1", None, 10).unwrap().entries.len(), 1);
    assert!(!dir.path().join("gal/usage/v1").exists());
    let path = dir.path().join("gal/evidence/v1/run-1/evidence");
    fs::remove_file(path.join("event-1.manifest.json")).unwrap();
    fs::write(path.join(".other.manifest.json.tmp"), b"partial").unwrap();
    assert!(store
        .list_page("run-1", None, 10)
        .unwrap()
        .entries
        .is_empty());
    assert!(matches!(
        store.read("run-1", "event-1"),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn freeze_keeps_entry_terminals_and_corrections_in_separate_memberships() {
    use pipeline::report::{freeze_inputs, EvidenceMembership};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let mut begin = event("begin");
    begin.run_id = "entry-one".into();
    begin.source_kind = "operation-begin".into();
    begin.content = serde_json::json!({"run_id": "run-1"});
    store.publish(&begin).unwrap();
    let mut end = begin.clone();
    end.event_id = "end".into();
    end.source_kind = "operation-end".into();
    store.publish(&end).unwrap();
    let mut correction = event("correction");
    correction.run_id = "entry-two".into();
    correction.event_id = "correction".into();
    correction.source_kind = "correction".into();
    store.publish(&correction).unwrap();
    let frozen = freeze_inputs(dir.path(), "run-1").unwrap();
    assert!(frozen
        .scoped_evidence
        .iter()
        .any(|e| e.event_id == "end" && e.membership == EvidenceMembership::Run));
    assert!(frozen
        .scoped_evidence
        .iter()
        .any(|e| e.event_id == "correction" && e.membership == EvidenceMembership::Context));
    let mut late = end.clone();
    late.event_id = "late".into();
    store.publish(&late).unwrap();
    assert!(frozen.verify(dir.path()).is_ok());
    fs::write(
        dir.path()
            .join("gal/evidence/v1/entry-one/evidence/end.record.json"),
        b"tampered",
    )
    .unwrap();
    assert!(matches!(
        frozen.verify(dir.path()),
        Err(pipeline::report::FreezeError::Integrity(_))
    ));
}

#[test]
fn conflicting_operation_copies_fail_freeze() {
    use pipeline::report::{freeze_inputs, FreezeError};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let mut original = event("one");
    original.source_kind = "operation-end".into();
    store.publish(&original).unwrap();
    let mut copy = original.clone();
    copy.run_id = "entry-one".into();
    copy.content = serde_json::json!("different");
    store.publish(&copy).unwrap();
    assert!(matches!(
        freeze_inputs(dir.path(), "run-1"),
        Err(FreezeError::Integrity(_))
    ));
}

#[test]
fn roster_version_handles_absent_valid_and_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("plugins/gal-core/conventions/governance-report.md");
    assert_eq!(
        read_design_roster_version(dir.path()).unwrap(),
        parse_design_roster_version(embedded_roster())
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for (text, version, reason) in [
        ("no version", None, Some("roster-absent")),
        (
            "```\nRoster-Version: ignored\n```\nRoster-Version: 2026.1\n",
            Some("2026.1"),
            None,
        ),
        (
            "Roster-Version: 2026.1\nRoster-Version: 2026.2\n",
            None,
            Some("roster-malformed"),
        ),
        (
            "Roster-Version: bad value\n",
            None,
            Some("roster-malformed"),
        ),
    ] {
        fs::write(&path, text).unwrap();
        let result = read_design_roster_version(dir.path()).unwrap();
        assert_eq!(result.design_roster_version.as_deref(), version);
        assert_eq!(result.reason.as_deref(), reason);
    }
}

fn design_input(version: Option<&str>, reason: Option<&str>) -> MetricInput {
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let mut run = event("run");
    run.event_id = "run".into();
    run.operation_id = "run-1".into();
    run.content = serde_json::json!({
        "design_roster_version": version,
        "design_roster_reason": reason,
    });
    store.publish(&run).unwrap();
    for (event_id, kind, phase, content) in [
        (
            "boundary",
            "gate-result",
            "gate",
            serde_json::json!({"gate": "boundary"}),
        ),
        (
            "unknown-gate",
            "gate-result",
            "gate",
            serde_json::json!({"gate_id": "undeclared", "outcome": "fail"}),
        ),
        (
            "unknown-kind",
            "future-evidence-kind",
            "audit",
            serde_json::json!({}),
        ),
        (
            "verification-expected",
            "verification-expected",
            "receipt-verification",
            serde_json::json!({"consumer":"doctor"}),
        ),
        (
            "verification",
            "verification",
            "receipt-verification",
            serde_json::json!({"decision":"reject"}),
        ),
        (
            "audit-usage",
            "attempt-usage",
            "AUDIT",
            serde_json::json!({"role": {"value":"AUDITOR"}}),
        ),
        (
            "transition",
            "transition",
            "pipeline",
            serde_json::json!({"duration_ms": 23}),
        ),
    ] {
        let mut record = event("");
        record.event_id = event_id.into();
        record.operation_id = if phase == "receipt-verification" {
            "receipt-op".into()
        } else {
            event_id.into()
        };
        record.source_kind = kind.into();
        record.phase = phase.into();
        record.content = content;
        if kind == "attempt-usage" {
            record.attempt_id = Some("audit-attempt".into());
        }
        store.publish(&record).unwrap();
    }
    let mut input = MetricInput::from_frozen(&freeze_inputs(dir.path(), "run-1").unwrap()).unwrap();
    input.cutoff_unix_ms = 100;
    input
}

#[test]
fn report_design_attributes_shared_cost_and_unmapped() {
    use dispatch::usage::{
        Availability, CounterRelation, CounterSemantics, DescendantScope, Metric,
        ObservationWindow, TokenCount, TokenMetric, UsageObservation,
    };
    use pipeline::usage::reconcile::Amount;
    use pipeline::usage::{ClockDomain, ElapsedInterval, ObservationRecord};

    let active = parse_design_roster_version(embedded_roster());
    let mut input = design_input(active.design_roster_version.as_deref(), None);
    let observation = |id: &str, attempt: Option<&str>, phase: &str, tokens| {
        let mut observation = UsageObservation::new();
        observation.identity.run_id = Some("run-1".into());
        observation.identity.task_id = Some("task".into());
        observation.identity.attempt_id = attempt.map(str::to_owned);
        observation.identity.phase = Some(phase.into());
        observation.tokens.input = TokenMetric {
            count: Metric {
                value: Availability::Reported {
                    value: TokenCount::new(tokens).unwrap(),
                },
                semantics: CounterSemantics::Delta,
                descendants: DescendantScope::Own,
                window: Some(ObservationWindow::new(1, 11).unwrap()),
            },
            relation: CounterRelation::Exclusive,
        };
        ObservationRecord {
            observation_id: id.into(),
            observation,
        }
    };
    input.observations = vec![
        observation("audit-usage", Some("audit-attempt"), "audit", 17),
        observation("test-usage", None, "test", 3),
        observation("unmapped-usage", None, "other", 5),
    ];
    input.intervals = vec![ElapsedInterval {
        attempt_id: "audit-attempt".into(),
        start_unix_ms: 1,
        end_unix_ms: 11,
        clock: ClockDomain::Controller,
    }];
    let report = design_effectiveness(&input, "actual", embedded_roster()).unwrap();
    assert_eq!(report.state, MetricState::ObservedSubset);
    assert_eq!(report.rows.len(), 6);
    assert_eq!(report.reason, None);
    assert_eq!(report.causal_effect, CausalEffect::Unknown);
    assert_eq!(report.shared_cost.len(), 2);
    assert!(report
        .shared_cost
        .iter()
        .all(|shared| shared.design_ids == ["boundary-check", "test-audit-separation",]));
    assert!(report.shared_cost.iter().any(|shared| matches!(
        &shared.cost,
        DesignCost::Usage { contribution_id, contribution }
            if contribution_id == "audit-usage/input"
                && contribution.contributed == Some(Amount::Tokens(17))
    )));
    assert!(report.shared_cost.iter().any(|shared| matches!(
        &shared.cost,
        DesignCost::AttemptDuration { attempt_id, milliseconds: 10 } if attempt_id == "audit-attempt"
    )));
    let row = |id| report.rows.iter().find(|row| row.design_id == id).unwrap();
    assert_eq!(row("boundary-check").coverage.observed, 1);
    assert!(row("boundary-check").direct_cost.is_empty());
    assert!(matches!(
        row("test-audit-separation").direct_cost.as_slice(),
        [DesignCost::Usage { contribution_id, contribution }]
            if contribution_id == "test-usage/input"
                && contribution.contributed == Some(Amount::Tokens(3))
    ));
    let receipt = row("receipt-binding");
    assert_eq!(
        (receipt.coverage.observed, receipt.coverage.decidable),
        (1, 1)
    );
    assert_eq!(receipt.receipt_outcomes.as_ref().unwrap().blocked(), 0);
    assert!(matches!(
        row("coordinator-constraints").direct_cost.as_slice(),
        [DesignCost::OperationDuration { operation_id, milliseconds: 23 }]
            if operation_id == "transition"
    ));
    assert!(report.rows.iter().chain([&report.unmapped]).all(|row| {
        row.cost_basis == DesignCostBasis::MeasuredDirect && row.coverage.expected.is_none()
    }));
    assert_eq!(report.unmapped.coverage.observed, 4);
    assert!(report
        .unmapped
        .opportunities
        .iter()
        .any(|o| { o.gate_id.as_deref() == Some("undeclared") && o.outcomes.contains("fail") }));
    assert!(report
        .unmapped
        .opportunities
        .iter()
        .any(|o| o.kind == "future-evidence-kind"));
    assert!(matches!(
        report.unmapped.direct_cost.as_slice(),
        [DesignCost::Usage { contribution_id, contribution }]
            if contribution_id == "unmapped-usage/input"
                && contribution.contributed == Some(Amount::Tokens(5))
    ));
}

#[test]
fn report_design_checks_roster_versions() {
    let active = parse_design_roster_version(embedded_roster());
    let matched = design_effectiveness(
        &design_input(active.design_roster_version.as_deref(), None),
        "actual",
        embedded_roster(),
    )
    .unwrap();
    assert_eq!(matched.reason, None);
    for (version, reason) in [
        (Some("earlier.v1"), None),
        (None, Some("roster-absent")),
        (None, Some("roster-malformed")),
    ] {
        let report =
            design_effectiveness(&design_input(version, reason), "actual", embedded_roster())
                .unwrap();
        assert_eq!(report.reason, Some("roster-version-mismatch"));
        assert_eq!(report.active_roster_version, active.design_roster_version);
        assert_eq!(report.run_roster_version.as_deref(), version);
        assert_eq!(report.run_roster_reason.as_deref(), reason);
        assert_eq!(report.state, MetricState::ObservedSubset);
        assert_eq!(report.rows, matched.rows);
        assert_eq!(report.unmapped.coverage, matched.unmapped.coverage);
        assert_eq!(report.unmapped.state, MetricState::ObservedSubset);
    }
}

#[test]
fn report_design_rejects_invalid_roster() {
    let input = design_input(Some("valid"), None);
    for (text, reason) in [
        ("", "roster-absent"),
        ("~~~~\nRoster-Version: hidden\n~~~\n~~~~\n", "roster-absent"),
        ("Roster-Version: bad value\n", "roster-malformed"),
        ("Roster-Version: valid\nRoster-Version: duplicate\n", "roster-malformed"),
        ("Roster-Version: valid\n", "roster-malformed"),
        (
            "Roster-Version: valid\n| Design ID | Opportunity keys | Cost keys |\n| --- | --- | --- |\n| `broken` | `record:verification` | `gate_id:bad` |\n",
            "roster-malformed",
        ),
    ] {
        let report = design_effectiveness(&input, "actual", text).unwrap();
        assert_eq!(report.reason, Some(reason));
        assert_eq!(report.state, MetricState::Unavailable);
        assert!(report.rows.is_empty());
        assert!(report.shared_cost.is_empty());
        assert_eq!(report.unmapped.state, MetricState::Unavailable);
    }
}

#[test]
fn report_design_embeds_the_source_roster() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/gal-core/conventions/governance-report.md");
    let source = fs::read_to_string(path).unwrap();
    assert_eq!(embedded_roster().as_bytes(), source.as_bytes());
    let version = parse_design_roster_version(embedded_roster());
    assert_eq!(version, parse_design_roster_version(&source));
    assert_eq!(version.reason, None);
    assert!(version.design_roster_version.is_some());
    let report = design_effectiveness(
        &design_input(version.design_roster_version.as_deref(), None),
        "actual",
        embedded_roster(),
    )
    .unwrap();
    assert_eq!(
        report
            .rows
            .iter()
            .map(|row| row.design_id.as_str())
            .collect::<Vec<_>>(),
        [
            "receipt-binding",
            "boundary-check",
            "test-audit-separation",
            "retry-resume",
            "coordinator-constraints",
            "recurring-correction",
        ]
    );
}

#[test]
fn scoped_references_preserve_context_without_admitting_unrelated_runs() {
    use pipeline::report::{freeze_inputs, EvidenceMembership, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let mut current = event("current");
    current.content = serde_json::json!({"incident_ids":["old-attempt"],
        "evidence_refs":[{"scope":"history","evidence_id":"proof"}],
        "parent_attempt_id":"missing", "implement_fix_attempt_id":"ambiguous"});
    store.publish(&current).unwrap();
    let mut prior = event("history");
    prior.run_id = "history".into();
    prior.event_id = "old".into();
    prior.operation_id = "old-operation".into();
    prior.attempt_id = Some("old-attempt".into());
    prior.task_id = Some("task".into());
    prior.phase = "test".into();
    prior.content = serde_json::json!({"repair_round":1});
    store.publish(&prior).unwrap();
    let mut next = prior.clone();
    next.event_id = "next".into();
    next.attempt_id = Some("next-attempt".into());
    next.content = serde_json::json!({"repair_round":2});
    store.publish(&next).unwrap();
    let mut proof = prior.clone();
    proof.event_id = "proof".into();
    proof.attempt_id = None;
    store.publish(&proof).unwrap();
    for scope in ["other-one", "other-two"] {
        let mut other = event("unrelated");
        other.run_id = scope.into();
        other.event_id = "ambiguous".into();
        other.operation_id = scope.into();
        store.publish(&other).unwrap();
    }
    let frozen = freeze_inputs(dir.path(), "run-1").unwrap();
    assert_eq!(frozen.evidence_ids.len(), 1);
    assert_eq!(frozen.scoped_evidence.len(), 4);
    assert!(frozen
        .scoped_evidence
        .iter()
        .filter(|e| e.scope == "history")
        .all(|e| e.membership == EvidenceMembership::Context));
    assert_eq!(
        MetricInput::from_frozen(&frozen)
            .unwrap()
            .run_records()
            .count(),
        1
    );
    assert!(frozen
        .missing_references
        .iter()
        .any(|r| r.reference == "missing" && r.reason == "evidence-unavailable"));
    assert!(frozen
        .missing_references
        .iter()
        .any(|r| r.reference == "ambiguous" && r.reason == "run-association-unknown"));
    frozen.verify(dir.path()).unwrap();
}

#[test]
fn entry_originals_and_saved_copies_are_both_verified_but_count_once() {
    use pipeline::report::{freeze_inputs, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let run = event("same");
    store.publish(&run).unwrap();
    let mut copy = run.clone();
    copy.run_id = "entry-one".into();
    store.publish(&copy).unwrap();
    let frozen = freeze_inputs(dir.path(), "run-1").unwrap();
    assert_eq!(frozen.scoped_evidence.len(), 2);
    assert_eq!(
        MetricInput::from_frozen(&frozen)
            .unwrap()
            .run_records()
            .count(),
        1
    );
    fs::write(
        dir.path()
            .join("gal/evidence/v1/entry-one/evidence/event-1.record.json"),
        b"changed",
    )
    .unwrap();
    assert!(frozen
        .verify(dir.path())
        .unwrap_err()
        .to_string()
        .contains("integrity-failure"));
}

#[test]
fn event_identity_does_not_collapse_distinct_scopes_or_operations() {
    use pipeline::report::{freeze_inputs, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    store.publish(&event("run")).unwrap();
    let mut correction = event("context");
    correction.run_id = "entry-correction".into();
    correction.operation_id = "correction-op".into();
    correction.source_kind = "correction".into();
    store.publish(&correction).unwrap();
    let frozen = freeze_inputs(dir.path(), "run-1").unwrap();
    assert_eq!(frozen.scoped_evidence.len(), 2);
    let input = MetricInput::from_frozen(&frozen).unwrap();
    assert_eq!(
        input.run_records().next().unwrap().content,
        serde_json::json!("run")
    );
    assert_eq!(input.evidence.len(), 2);
    frozen.verify(dir.path()).unwrap();
}

#[test]
fn replay_ignores_late_appends_and_freeze_excludes_future_records() {
    use pipeline::report::{freeze_inputs, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let current = event("current");
    store.publish(&current).unwrap();
    let mut future = current.clone();
    future.event_id = "future".into();
    future.recorded_at_unix_ms = u64::MAX;
    store.publish(&future).unwrap();
    let frozen = freeze_inputs(dir.path(), "run-1").unwrap();
    let before = MetricInput::from_frozen(&frozen).unwrap();
    let cutoff = frozen.cutoff_unix_ms;
    let mut late = current.clone();
    late.event_id = "late".into();
    store.publish(&late).unwrap();
    let mut unrelated = late.clone();
    unrelated.run_id = "unrelated".into();
    store.publish(&unrelated).unwrap();
    fs::write(
        dir.path()
            .join("gal/evidence/v1/unrelated/evidence/late.record.json"),
        b"bad",
    )
    .unwrap();
    frozen.verify(dir.path()).unwrap();
    assert_eq!(MetricInput::from_frozen(&frozen).unwrap(), before);
    assert_eq!(frozen.cutoff_unix_ms, cutoff);
    assert_eq!(frozen.evidence_ids.len(), 1);
    assert_eq!(store.read("run-1", "event-1").unwrap(), current);
}

#[test]
fn reference_digest_mismatch_fails_before_derivation() {
    use pipeline::report::freeze_inputs;
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let mut record = event("reference");
    record.content =
        serde_json::json!({"evidence_refs":[{"evidence_id":"proof", "sha256":"incorrect"}]});
    store.publish(&record).unwrap();
    let mut proof = event("proof");
    proof.run_id = "historical".into();
    proof.event_id = "proof".into();
    store.publish(&proof).unwrap();
    assert!(freeze_inputs(dir.path(), "run-1")
        .unwrap_err()
        .to_string()
        .contains("integrity-failure"));
}

#[test]
fn usage_evidence_deduplicates_shared_observations_and_rejects_conflicts() {
    use dispatch::usage::UsageObservation;
    use pipeline::report::{freeze_inputs, MetricInput};
    use pipeline::usage::{ObservationRecord, SnapshotEvidence, UsageStore};
    let dir = tempfile::tempdir().unwrap();
    let store = UsageStore::open(dir.path()).unwrap();
    let observation = |id: &str| ObservationRecord {
        observation_id: id.into(),
        observation: UsageObservation::new(),
    };
    let first = SnapshotEvidence {
        schema_version: 1,
        snapshot_id: "first".into(),
        run_id: "run-1".into(),
        cutoff_unix_ms: 1,
        observations: vec![observation("shared"), observation("a")],
        intervals: vec![],
    };
    store.publish(&first).unwrap();
    let mut second = first.clone();
    second.snapshot_id = "second".into();
    second.observations = vec![observation("shared"), observation("b")];
    store.publish(&second).unwrap();
    let frozen = freeze_inputs(dir.path(), "run-1").unwrap();
    assert_eq!(frozen.observations.len(), 3);
    assert_eq!(
        MetricInput::from_frozen(&frozen)
            .unwrap()
            .observations
            .len(),
        3
    );
    frozen.verify(dir.path()).unwrap();
    let mut conflict = second.clone();
    conflict.snapshot_id = "conflict".into();
    conflict.observations[0].observation.schema_version = 0;
    store.publish(&conflict).unwrap();
    assert!(freeze_inputs(dir.path(), "run-1")
        .unwrap_err()
        .to_string()
        .contains("integrity-failure"));
    frozen.verify(dir.path()).unwrap();
    fs::write(
        dir.path()
            .join("gal/usage/v1/run-1/evidence/first.record.json"),
        b"bad",
    )
    .unwrap();
    assert!(frozen
        .verify(dir.path())
        .unwrap_err()
        .to_string()
        .contains("integrity-failure"));
}

#[test]
fn uncommitted_capture_is_a_saved_gap_and_never_repaired_by_freeze() {
    use pipeline::report::{freeze_inputs, MetricInput};
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("gal/usage/v1/run/evidence");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("incomplete.record.json");
    fs::write(&path, b"uncommitted").unwrap();
    let frozen = freeze_inputs(dir.path(), "run").unwrap();
    let input = MetricInput::from_frozen(&frozen).unwrap();
    assert_eq!(input.missing_references.len(), 1);
    assert_eq!(input.missing_references[0].source_id, "incomplete");
    assert_eq!(input.missing_references[0].reason, "capture-write-gap");
    assert!(!input.missing_references[0].remedy.is_empty());
    assert!(frozen.usage_evidence_ids.is_empty());
    frozen.verify(dir.path()).unwrap();
    assert_eq!(fs::read(path).unwrap(), b"uncommitted");
}

#[test]
fn report_cutoff_keeps_the_source_set_after_late_appends() {
    use pipeline::report::{freeze_inputs_at, EvidenceMembership};
    use pipeline::usage::{SnapshotEvidence, UsageStore};
    const CUTOFF: u64 = 100;
    let dir = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(dir.path()).unwrap();
    let usage = UsageStore::open(dir.path()).unwrap();
    // Publishes one run record, one linked entry record and one correction.
    let publish_evidence = |suffix: &str, recorded_at_unix_ms: u64| {
        for (scope, kind) in [
            ("run-1", "run"),
            ("entry-one", "operation-begin"),
            ("entry-two", "correction"),
        ] {
            let mut record = event(kind);
            record.run_id = scope.into();
            record.event_id = format!("{kind}-{suffix}");
            record.operation_id = format!("{kind}-{suffix}");
            record.source_kind = kind.into();
            record.recorded_at_unix_ms = recorded_at_unix_ms;
            record.content = serde_json::json!({"run_id": "run-1"});
            store.publish(&record).unwrap();
        }
    };
    let publish_usage = |snapshot_id: &str, cutoff_unix_ms: u64| {
        usage
            .publish(&SnapshotEvidence {
                schema_version: 1,
                snapshot_id: snapshot_id.into(),
                run_id: "run-1".into(),
                cutoff_unix_ms,
                observations: vec![],
                intervals: vec![],
            })
            .unwrap();
    };
    publish_evidence("kept", CUTOFF);
    publish_usage("usage-kept", CUTOFF);

    let before = freeze_inputs_at(dir.path(), "run-1", CUTOFF).unwrap();
    assert_eq!(before.cutoff_unix_ms, CUTOFF);
    let members = |frozen: &pipeline::report::FrozenInputs| {
        let mut members: Vec<_> = frozen
            .scoped_evidence
            .iter()
            .map(|entry| (entry.event_id.clone(), entry.membership.clone()))
            .collect();
        members.sort();
        members
    };
    assert_eq!(
        members(&before),
        [
            ("correction-kept".to_owned(), EvidenceMembership::Context),
            ("operation-begin-kept".to_owned(), EvidenceMembership::Run),
            ("run-kept".to_owned(), EvidenceMembership::Run),
        ]
    );
    assert_eq!(
        before.usage_evidence_ids.keys().collect::<Vec<_>>(),
        ["usage-kept"]
    );

    publish_evidence("late", CUTOFF + 1);
    publish_usage("usage-late", CUTOFF + 1);

    let after = freeze_inputs_at(dir.path(), "run-1", CUTOFF).unwrap();
    assert_eq!(after, before);
    after.verify(dir.path()).unwrap();

    let current = freeze_inputs(dir.path(), "run-1").unwrap();
    assert!(current.cutoff_unix_ms > CUTOFF + 1);
    assert_eq!(current.scoped_evidence.len(), 6);
    assert_eq!(current.usage_evidence_ids.len(), 2);
}
