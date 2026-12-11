#[test]
fn historical_source_versions() {
    let receipt = "run_id: entry-run\noverall: pass\n";
    let mut binding = serde_json::json!({"head":"base"});
    super::embed_entry_receipt(
        &mut binding,
        std::path::Path::new("preflight.receipt.md"),
        receipt,
    );
    assert_eq!(binding["receipt_text"], receipt);
    assert_eq!(binding["receipt_path"], "preflight.receipt.md");
    assert_eq!(binding["receipt_sha256"], super::digest(receipt.as_bytes()));
    assert_eq!(binding["head"], "base");
}
#[test]
fn recovery_successor_attempt_must_be_unused() {
    let root = tempfile::tempdir().unwrap();
    assert!(super::ensure_successor_attempt_unused(root.path(), "candidate").is_ok());
    std::fs::create_dir(root.path().join("candidate")).unwrap();
    assert!(super::ensure_successor_attempt_unused(root.path(), "candidate").is_err());
}
#[test]
fn recovery_without_coordinator_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let error = super::read_recovery_investigation_in(
        root.path(),
        std::path::Path::new("fixture.prompt.md"),
        "missing",
        "attempt",
        "test",
        None,
    )
    .unwrap_err();
    assert!(
        error.contains("recovery coordinator unavailable"),
        "{error}"
    );
    assert!(!root.path().join(".dev").exists());
}

#[test]
fn recovery_options_reject_incomplete_and_mixed_requests() {
    let cases: &[&[&str]] = &[
        &["--recover-attempt", "attempt"],
        &["--recovery-evidence", "evidence"],
        &["--recover-attempt", "", "--recovery-evidence", "evidence"],
        &[
            "--recover-attempt",
            "attempt",
            "--recover-attempt",
            "other",
            "--recovery-evidence",
            "evidence",
        ],
        &[
            "--recover-attempt",
            "attempt",
            "--recovery-evidence",
            "evidence",
            "--phase",
            "audit",
        ],
        &[
            "--recover-attempt",
            "attempt",
            "--recovery-evidence",
            "evidence",
            "--phase",
            "implement",
        ],
        &[
            "--recover-attempt",
            "attempt",
            "--recovery-evidence",
            "evidence",
            "--phase",
            "test",
            "--resume",
        ],
    ];
    for case in cases {
        let mut args = vec!["pipeline".to_string(), "plan.prompt.md".to_string()];
        args.extend(case.iter().map(|s| s.to_string()));
        assert!(super::parse(&args).is_err(), "{case:?}");
    }
}

#[test]
fn recovery_investigation_checks_schema_and_paths() {
    use std::{fs, path::Path};
    let dir = tempfile::tempdir().unwrap();
    let canonical_root = fs::canonicalize(dir.path()).unwrap();
    let root = canonical_root.as_path();
    assert!(std::process::Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "initial"
        ])
        .status()
        .unwrap()
        .success());
    let evidence = ".dev/pipeline/plan/task/recovery/attempt.json";
    let mut state =
        pipeline::coordinator::CoordinatorState::new_legacy("plan", "prompt", "task", "test");
    state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
        version: 1,
        run_id: "run".into(),
        canonical_worktree: "root".into(),
        plan_scope: "plan".into(),
        host_session: None,
        host_window: None,
    });
    state.execution_binding = Some(pipeline::coordinator::ExecutionBinding {
        version: 1,
        binding_scope: "scope".into(),
        worktree_root: "root".into(),
        executable_path: "exe".into(),
        executable_sha256: "hash".into(),
    });
    let state_path = root.join(".dev/pipeline/plan/coordinator.json");
    fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    fs::write(state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let binding = serde_json::json!({"schema_version":1,"canonical_worktree":"root","canonical_prompt_path":"prompt","plan_scope":"plan","run_id":"run","task_id":"task","phase":"test","commit":"commit","prompt_sha256":"prompt","execution_binding_sha256":"binding","baseline_sha256":"baseline","authority":{"kind":"regression","argv":[],"acceptance_sha256":"hash"}});
    let key = test_engine::operation_record::operation_key(&binding).unwrap();
    let runtime = format!(".dev/pipeline/plan/task/operations/{key}/attempt/claim.json");
    let claim = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":"attempt","original_lineage_id":"attempt","predecessor_attempt_id":null,"owner":{"pid":1,"process_birth":null},"driver_attempt":null,"coordinator_revision":null});
    fs::create_dir_all(root.join(evidence).parent().unwrap()).unwrap();
    fs::create_dir_all(root.join(&runtime).parent().unwrap()).unwrap();
    let claim_bytes = serde_json::to_vec(&claim).unwrap();
    fs::write(root.join(&runtime), &claim_bytes).unwrap();
    let value = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":"attempt","expected_revision":7,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":runtime,"sha256":super::digest(&claim_bytes)}]});
    let check = || {
        super::read_recovery_investigation_in(
            root,
            Path::new("plan.prompt.md"),
            evidence,
            "attempt",
            "test",
            Some("task"),
        )
    };
    fs::write(root.join(evidence), value.to_string()).unwrap();
    let request = check().unwrap().request;
    assert_eq!(request.expected_revision, 7);
    assert_eq!(
        request.recovery_evidence_sha256,
        super::digest(value.to_string().as_bytes())
    );
    assert_eq!(request.prompt_sha256, state.prompt_sha256);
    assert_eq!(
        request.execution_binding_sha256,
        state.execution_binding.as_ref().unwrap().digest().unwrap()
    );
    for (field, replacement) in [
        ("schema_version", serde_json::json!(2)),
        ("record_kind", serde_json::json!("wrong")),
        ("reason", serde_json::json!("  ")),
        ("refs", serde_json::json!([])),
        ("binding_digest", serde_json::json!("wrong")),
        ("unexpected", serde_json::json!(true)),
    ] {
        let mut invalid = value.clone();
        invalid[field] = replacement;
        fs::write(root.join(evidence), invalid.to_string()).unwrap();
        assert!(check().is_err(), "{field}");
    }
    for field in [
        "schema_version",
        "record_kind",
        "predecessor_attempt_id",
        "expected_revision",
        "operation_key",
        "binding_digest",
        "reason",
        "refs",
    ] {
        let mut invalid = value.clone();
        invalid.as_object_mut().unwrap().remove(field);
        fs::write(root.join(evidence), invalid.to_string()).unwrap();
        assert!(check().is_err(), "missing {field}");
    }
    for (field, replacement) in [
        ("kind", "unknown"),
        ("path", "../escape"),
        ("path", "/absolute"),
        ("path", ".dev/pipeline/plan/task/recovery/attempt.json"),
        ("sha256", "invalid"),
    ] {
        let mut invalid = value.clone();
        invalid["refs"][0][field] = replacement.into();
        fs::write(root.join(evidence), invalid.to_string()).unwrap();
        assert!(check().is_err(), "ref {field}: {replacement}");
    }
    fs::write(root.join(evidence), value.to_string()).unwrap();
    assert!(super::read_recovery_investigation_in(
        root,
        Path::new("plan.prompt.md"),
        &runtime,
        "attempt",
        "test",
        Some("task")
    )
    .is_err());
    #[cfg(unix)]
    {
        let target = root.join("claim-target");
        fs::rename(root.join(&runtime), &target).unwrap();
        std::os::unix::fs::symlink(&target, root.join(&runtime)).unwrap();
        assert!(check().is_err());
    }
    #[cfg(windows)]
    {
        let target = root.join("claim-target");
        fs::copy(root.join(&runtime), &target).unwrap();
        let link = root.join("linked-claim");
        if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
            fs::remove_file(root.join(&runtime)).unwrap();
            fs::rename(&link, root.join(&runtime)).unwrap();
            assert!(check().is_err());
        }
    }
    fs::write(
        root.join(evidence),
        b"{\"schema_version\":1,\"schema_version\":1}",
    )
    .unwrap();
    assert!(check().is_err());
    fs::write(root.join(evidence), b"{").unwrap();
    assert!(check().is_err());
}

#[test]
fn recovery_fix_request_names_the_dispatch_phase_of_the_fix_coordinator_phase() {
    use std::{fs, path::Path};
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "initial"
        ])
        .status()
        .unwrap()
        .success());
    let task = format!("{}-{:02}", 'T', 1);
    let mut state =
        pipeline::coordinator::CoordinatorState::new_legacy("plan", "prompt", task.as_str(), "fix");
    state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
        version: 1,
        run_id: "run".into(),
        canonical_worktree: "root".into(),
        plan_scope: "plan".into(),
        host_session: None,
        host_window: None,
    });
    state.execution_binding = Some(pipeline::coordinator::ExecutionBinding {
        version: 1,
        binding_scope: "scope".into(),
        worktree_root: "root".into(),
        executable_path: "exe".into(),
        executable_sha256: "hash".into(),
    });
    let state_path = root.join(".dev/pipeline/plan/coordinator.json");
    fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let binding = serde_json::json!({"schema_version":1,"canonical_worktree":"root","canonical_prompt_path":"prompt","plan_scope":"plan","run_id":"run","task_id":task,"phase":"fix","commit":"commit","prompt_sha256":"prompt","execution_binding_sha256":"binding","baseline_sha256":"baseline","authority":{"kind":"fix","fix_authority_sha256":"authority"}});
    let key = test_engine::operation_record::operation_key(&binding).unwrap();
    let runtime = format!(".dev/pipeline/plan/{task}/operations/{key}/attempt/claim.json");
    let claim = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":"attempt","original_lineage_id":"attempt","predecessor_attempt_id":null,"owner":{"pid":1,"process_birth":null},"driver_attempt":null,"coordinator_revision":null});
    let evidence = format!(".dev/pipeline/plan/{task}/recovery/attempt.json");
    fs::create_dir_all(root.join(&evidence).parent().unwrap()).unwrap();
    fs::create_dir_all(root.join(&runtime).parent().unwrap()).unwrap();
    let claim_bytes = serde_json::to_vec(&claim).unwrap();
    fs::write(root.join(&runtime), &claim_bytes).unwrap();
    let value = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":"attempt","expected_revision":0,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":runtime,"sha256":super::digest(&claim_bytes)}]});
    fs::write(root.join(&evidence), value.to_string()).unwrap();
    let read = |phase: &str| {
        super::read_recovery_investigation_in(
            &root,
            Path::new("plan.prompt.md"),
            &evidence,
            "attempt",
            phase,
            Some(task.as_str()),
        )
    };
    let request = read("implement").unwrap().request;
    assert_eq!(
        request.operation,
        pipeline::coordinator::RecoveryOperationKind::Fix
    );
    assert_eq!(request.phase, "fix");
    assert!(
        read("test").is_err(),
        "a fix coordinator phase is no test request"
    );
    assert!(read("audit").is_err());
    state.phase = "test".into();
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(
        read("implement").is_err(),
        "a test coordinator phase is no fix request"
    );
}

#[test]
fn recovery_action_rejects_unknown_and_duplicate_fields() {
    let task = format!("{}-{:02}", 'T', 1);
    let action = serde_json::json!({
        "kind": "recover_operation",
        "binding": {
            "request": {
                "expected_revision": 1, "operation": "regression", "plan_scope": "plan",
                "run_id": "run", "task_id": task, "phase": "test",
                "predecessor_attempt_id": "attempt", "operation_key": "key",
                "prompt_sha256": "prompt", "execution_binding_sha256": "binding",
                "commit": "commit", "recovery_evidence_sha256": "evidence"
            },
            "recovery_evidence": format!(".dev/pipeline/plan/{task}/recovery/attempt.json")
        }
    });
    let args = |value: String| vec!["pipeline".into(), "plan.prompt.md".into(), value];
    assert_eq!(
        super::parse(&args(action.to_string())).unwrap().action,
        super::ContinuationAction::RecoverOperation
    );
    let mut extra = action.clone();
    extra["binding"]["unexpected"] = true.into();
    assert!(super::parse(&args(extra.to_string())).is_err());
    let duplicate = action.to_string().replacen(
        "\"kind\":\"recover_operation\"",
        "\"kind\":\"recover_operation\",\"kind\":\"recover_operation\"",
        1,
    );
    assert!(super::parse(&args(duplicate)).is_err());
}

#[test]
fn retained_operation_custody_stops_same_scope() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().join(".dev/pipeline/guide");
    std::fs::create_dir_all(root.join(".operation-custody")).unwrap();
    assert!(super::OperationCustody::acquire(repo.path(), "guide").is_err());
    assert!(root.join(".operation-custody").is_dir());
    assert!(super::OperationCustody::acquire(repo.path(), "other").is_ok());
}

fn fixture_task_id() -> String {
    format!("{}-{:02}", 'T', 1)
}

#[test]
fn workdir_observation_publisher_reuses_frozen_sample() {
    use pipeline::{report::EvidenceStore, usage::Publication};

    let common = tempfile::tempdir().unwrap();
    let store = EvidenceStore::open(common.path()).unwrap();
    let capture = PhaseEvidenceCapture {
        run_id: "fixture-run".into(),
        task: fixture_task_id(),
        phase: "test".into(),
        attempt: "fixture-attempt".into(),
        prompt_sha256: "a".repeat(64),
        head_sha: "b".repeat(40),
        membership: None,
        snapshots: Default::default(),
        workdir_observation_store: Some(store.clone()),
    };
    let observed = WorktreeObservation {
        status: WorktreeObservationStatus::ObservedChange,
        sampled_before: "epoch+10s".into(),
        sampled_after: "epoch+11s".into(),
        before_paths_sha256: Some(digest(b"[]")),
        after_paths_sha256: Some(digest(br#"["changed.txt"]"#)),
        changed_paths: Some(vec!["changed.txt".into()]),
    };
    let sample = WorkdirObservationSample {
        terminal_state: Some(&TerminalState::WorkdirChanged),
        worktree: Some(&observed),
        recorded_at_unix_ms: 11_500,
    };
    let publish = |sample| capture.publish_workdir_observation(&store, sample);
    let read = || {
        store
            .read(&capture.run_id, "workdir-observation-fixture-attempt")
            .unwrap()
    };

    assert_eq!(publish(&sample).unwrap(), Publication::Published);
    let first = read();
    assert_eq!(first.recorded_at_unix_ms, sample.recorded_at_unix_ms);
    assert_eq!(first.content["sampled_before"], observed.sampled_before);
    assert_eq!(first.content["sampled_after"], observed.sampled_after);
    assert_eq!(publish(&sample).unwrap(), Publication::Replayed);
    assert_eq!(read(), first);

    let conflicting_sample = WorkdirObservationSample {
        terminal_state: Some(&TerminalState::NoReceipt),
        worktree: None,
        ..sample
    };
    let error = publish(&conflicting_sample).unwrap_err();
    assert!(
        error.contains("already exists with different content"),
        "{error}"
    );
    assert_eq!(read(), first);
}

#[test]
fn design_stop_counts_only_consecutive_authorized_same_gate_repairs() {
    let fixture = tempfile::tempdir().unwrap();
    let task = fixture_task_id();
    let write_attempt = |id: &str| {
        fs::write(
            fixture.path().join(format!("{id}.log")),
            format!(
                "attempt_id:       {id}\ntask_id: {task}\nphase: {}\nterminal_state: completed\n",
                if id.starts_with("fix") {
                    "implement"
                } else {
                    "audit"
                }
            ),
        )
        .unwrap();
    };
    let record = |round: u8,
                  fix: &str,
                  attempt: &str,
                  gate: &str,
                  premise: &str,
                  outcome: &str,
                  resolution: &str,
                  origin: &str| {
        format!(
                "Pipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":{round},\"attempt_id\":\"{attempt}\",\"implement_fix_attempt_id\":\"{fix}\",\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"{gate}\",\"premise_id\":\"{premise}\",\"premise_text\":\"reproduce premise\",\"outcome\":\"{outcome}\",\"findings\":[{{\"finding_id\":\"stable-finding\",\"severity\":\"medium\",\"origin\":\"{origin}\",\"resolution\":\"{resolution}\",\"evidence\":[\"src/lib.rs:10\"]}}]}}]}}",
                "a".repeat(64),
                "b".repeat(40)
            )
    };
    let two_failures = format!(
        "{}\n{}",
        record(
            1,
            "fix-1",
            "audit-1",
            "gate-a",
            "premise-a",
            "fail",
            "open",
            "fix-regression"
        ),
        record(
            2,
            "fix-2",
            "audit-2",
            "gate-a",
            "premise-a",
            "fail",
            "open",
            "missing-contract"
        )
    );
    for id in ["fix-1", "audit-1", "fix-2", "audit-2"] {
        write_attempt(id);
    }
    assert!(repeated_repair_failure(&two_failures, &task, fixture.path()).is_some());

    let different_gate = format!(
        "{}\n{}",
        record(
            1,
            "fix-1",
            "audit-1",
            "gate-a",
            "premise-a",
            "fail",
            "open",
            "fix-regression"
        ),
        record(
            2,
            "fix-2",
            "audit-2",
            "gate-b",
            "premise-a",
            "fail",
            "open",
            "fix-regression"
        )
    );
    assert!(repeated_repair_failure(&different_gate, &task, fixture.path()).is_none());
    let interrupted_by_pass = format!(
        "{}\n{}",
        record(
            1,
            "fix-1",
            "audit-1",
            "gate-a",
            "premise-a",
            "fail",
            "open",
            "fix-regression"
        ),
        record(
            2,
            "fix-2",
            "audit-2",
            "gate-a",
            "premise-a",
            "pass",
            "fixed",
            "fix-regression"
        )
    );
    assert!(repeated_repair_failure(&interrupted_by_pass, &task, fixture.path()).is_none());
    let initial_round = format!(
        "{}\n{}",
        record(
            0,
            "",
            "audit-0",
            "gate-a",
            "premise-a",
            "fail",
            "open",
            "initial"
        ),
        record(
            1,
            "fix-1",
            "audit-1",
            "gate-a",
            "premise-a",
            "fail",
            "open",
            "fix-regression"
        )
    );
    assert!(repeated_repair_failure(&initial_round, &task, fixture.path()).is_none());
}

#[test]
fn structured_security_gate_requires_explicit_completed_evidence() {
    let task = fixture_task_id();
    let evidence = |security_gate: &str, terminal: &str| {
        format!(
                "### [{task}]\nPipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"attempt-1\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"{terminal}\",\"security_gate\":\"{security_gate}\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"cli\",\"premise_id\":\"parse\",\"premise_text\":\"parse evidence\",\"outcome\":\"pass\",\"findings\":[]}}]}}",
                "a".repeat(64),
                "b".repeat(40)
            )
    };
    let safe = PipelineSafety {
        security_failed: false,
        requires_out_of_allowlist_fix: false,
        high_or_critical_finding_open: false,
    };
    let failed = PipelineSafety {
        security_failed: true,
        ..safe
    };
    assert_eq!(
        structured_security_gate(&evidence("fail", "completed"), "audit", &task),
        Ok(failed)
    );
    assert_eq!(
        structured_security_gate(&evidence("pass", "completed"), "audit", &task),
        Ok(safe)
    );
    assert_eq!(
        structured_security_gate(&evidence("pass", "started"), "audit", &task),
        Err(EvidenceRejection::Format)
    );
    assert_eq!(
        structured_security_gate("audit found a protected path", "audit", &task),
        Err(EvidenceRejection::Format)
    );
    assert_eq!(
        structured_security_gate(
            &format!(
                "{}\n{}",
                evidence("fail", "completed"),
                evidence("pass", "completed")
            ),
            "audit",
            &task
        ),
        Err(EvidenceRejection::Format)
    );
}

use super::*;

#[test]
fn carried_entry_fresh_and_resume_classification() {
    let prompt = format!(".dev/plans/carried-entry-{}.prompt.md", std::process::id());
    let fresh = parse(&["pipeline".into(), prompt.clone()]).unwrap();
    assert!(is_fresh_entry(&fresh));
    let resume = parse(&[
        "pipeline".into(),
        prompt,
        "--resume".into(),
        "--task".into(),
        format!("T-{:02}", 1),
        "--phase".into(),
        "implement".into(),
    ])
    .unwrap();
    assert!(!is_fresh_entry(&resume));
}

fn linked_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("primary");
    let worktree = temp.path().join("linked");
    fs::create_dir_all(primary.join(".dev/plans")).unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&primary, &["init", "-q", "-b", "main"]);
    git(
        &primary,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&primary, &["config", "user.name", "Fixture"]);
    fs::write(primary.join(".dev/plans/entry.prompt.md"), "prompt\n").unwrap();
    git(&primary, &["add", "--all"]);
    git(&primary, &["commit", "-qm", "fixture"]);
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            worktree.to_str().unwrap(),
        ],
    );
    (
        temp,
        worktree.clone(),
        worktree.join(".dev/plans/entry.prompt.md"),
    )
}

#[test]
fn recovery_refuses_retained_lock_and_projection_journal() {
    let (_temp, worktree, prompt) = linked_fixture();
    let primary = worktree.parent().unwrap().join("primary");
    let git = |cwd: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    fs::write(primary.join("primary-advance.txt"), "primary\n").unwrap();
    git(&primary, &["add", "--all"]);
    git(&primary, &["commit", "-qm", "fixture primary advance"]);
    let before_head = git(&worktree, &["rev-parse", "HEAD"]);
    let root = worktree.join(".dev/pipeline/entry");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir(root.join(".coordinator-revision-lock")).unwrap();
    let error = recover_entry_worktree(&prompt, &worktree).unwrap_err();
    assert!(error.contains("retained coordinator lock"), "{error}");
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
    assert!(!worktree.join("primary-advance.txt").exists());
    fs::remove_dir(root.join(".coordinator-revision-lock")).unwrap();
    fs::write(root.join("projection-journal.json"), b"pending").unwrap();
    let error = recover_entry_worktree(&prompt, &worktree).unwrap_err();
    assert!(error.contains("projection journal"), "{error}");
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
    fs::remove_file(root.join("projection-journal.json")).unwrap();

    let mut state = CoordinatorState::new_legacy("entry", "prompt-hash", "task", "implement");
    state.active_attempt = Some(pipeline::coordinator::ActiveAttempt {
        attempt_id: "attempt".into(),
        task_id: "task".into(),
        phase: "implement".into(),
        process_id: None,
        process_birth: None,
        dispatch_claimed: false,
        route_binding: None,
    });
    fs::write(
        root.join("coordinator.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    assert!(!recover_entry_worktree(&prompt, &worktree).unwrap());
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
    assert!(!worktree.join("primary-advance.txt").exists());

    state.active_attempt = None;
    state.checkpoint = Some(pipeline::coordinator::SemanticCheckpoint {
        checkpoint_id: "checkpoint".into(),
        revision: 1,
        task_id: "task".into(),
        phase: "implement".into(),
        prompt_sha256: "prompt-hash".into(),
        execution_binding_sha256: "binding-hash".into(),
        commit: None,
        kind: pipeline::coordinator::CheckpointKind::TaskQuality,
        consumed_receipt_id: None,
    });
    fs::write(
        root.join("coordinator.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    assert!(!recover_entry_worktree(&prompt, &worktree).unwrap());
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
    assert!(!worktree.join("primary-advance.txt").exists());
}

#[test]
fn recovery_skips_non_git_and_primary_checkouts_without_creating_custody() {
    let temp = tempfile::tempdir().unwrap();
    let prompt = temp.path().join(".dev/plans/entry.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, "prompt\n").unwrap();
    assert!(!recover_entry_worktree(&prompt, temp.path()).unwrap());
    assert!(!temp.path().join(".dev/pipeline").exists());

    let primary = temp.path().join("primary");
    fs::create_dir_all(&primary).unwrap();
    let output = std::process::Command::new("git")
        .current_dir(&primary)
        .args(["init", "-q", "-b", "main"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!recover_entry_worktree(&prompt, &primary).unwrap());
    assert!(!primary.join(".dev/pipeline").exists());
}

#[test]
fn recovery_owner_liveness_only_refuses_positive_identity() {
    assert!(recovery_owner_observed_alive(Some("birth"), Some("birth")));
    assert!(!recovery_owner_observed_alive(Some("birth"), None));
    assert!(!recovery_owner_observed_alive(None, None));
    assert!(!recovery_owner_observed_alive(Some("birth"), Some("other")));
}

#[test]
fn recovery_classifier_accepts_only_guarded_entry() {
    let prompt = format!(".dev/plans/recovery-entry-{}.prompt.md", std::process::id());
    let entry = vec!["pipeline".into(), prompt.clone()];
    assert_eq!(fresh_entry_prompt(&entry), Some(PathBuf::from(&prompt)));
    let task = format!("T-{:02}", 1);
    let resume = vec![
        "pipeline".into(),
        prompt.clone(),
        "--resume".into(),
        "--task".into(),
        task,
        "--phase".into(),
        "implement".into(),
    ];
    assert!(fresh_entry_prompt(&resume).is_none());
    let phase = vec![
        "pipeline".into(),
        prompt.clone(),
        "--phase".into(),
        "implement".into(),
    ];
    assert!(fresh_entry_prompt(&phase).is_none());
    for action in [
        "--status",
        "--submit-checkpoint-receipt",
        "--close",
        "--abandon",
    ] {
        assert!(fresh_entry_prompt(&["pipeline".into(), prompt.clone(), action.into()]).is_none());
    }
    let raw_spec = vec!["pipeline".into(), "task-spec.json".into()];
    assert!(fresh_entry_prompt(&raw_spec).is_none());
}

#[test]
fn recovery_rejects_target_escape_before_creating_custody_state() {
    let (_temp, worktree, _) = linked_fixture();
    let outside = worktree.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let target_prompt = outside.join("entry.prompt.md");
    fs::write(&target_prompt, "outside prompt\n").unwrap();
    let error = recover_entry_worktree(&target_prompt, &worktree).unwrap_err();
    assert!(error.contains("outside the linked worktree"), "{error}");
    assert!(!worktree.join(".dev/pipeline").exists());
}

#[cfg(windows)]
#[test]
fn recovery_rejects_junction_escape_before_creating_custody_state() {
    let (_temp, worktree, _) = linked_fixture();
    let outside = worktree.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let junction = worktree.join("redirected");
    let status = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "could not create fixture junction");

    let error = recover_entry_worktree(&junction.join("entry.prompt.md"), &worktree).unwrap_err();
    assert!(error.contains("parent resolves outside"), "{error}");
    assert!(!worktree.join(".dev/pipeline").exists());
}
use tempfile::TempDir;

#[test]
fn canonical_execution_criterion_artifact_set_refuses_missing_or_empty_files() {
    let task = format!("T-{:02}", 1);
    let prompt =
        |files: &str| format!("## Tasks\n\n- [ ] {task} — Touches `src/narrative.rs`.\n{files}");
    assert_eq!(
        super::criterion_artifact_paths(
            &prompt("  - **Files**: `src/declared.rs`\n"),
            std::iter::once(task.as_str()),
        ),
        Ok(std::collections::BTreeSet::from([
            "src/declared.rs".to_string()
        ]))
    );
    for files in ["", "  - **Files**:\n"] {
        let error = super::criterion_artifact_paths(&prompt(files), std::iter::once(task.as_str()))
            .unwrap_err();
        assert!(
            error.contains(&format!("invalid Files field for {task}")),
            "{files:?}: {error}"
        );
    }
}

#[test]
fn canonical_execution_observation_records_files_or_the_parser_error() {
    let task = format!("T-{:02}", 1);
    let prompt =
        |files: &str| format!("## Tasks\n\n- [ ] {task} — Touches `src/narrative.rs`.\n{files}");
    let valid = super::observation_request(
        "Resume",
        Some(&task),
        "test",
        &prompt("  - **Files**: `src/declared.rs`\n"),
    );
    assert_eq!(
        valid["allowed_files"],
        serde_json::json!(["src/declared.rs"])
    );
    assert!(valid.get("allowed_files_error").is_none(), "{valid}");
    for files in ["", "  - **Files**:\n"] {
        let refused = super::observation_request("Resume", Some(&task), "test", &prompt(files));
        assert_eq!(refused["allowed_files"], serde_json::json!([]));
        assert_eq!(
            refused["allowed_files_error"],
            serde_json::json!(
                pipeline::task_spec::parse_plan_task_files(&prompt(files), &task)
                    .unwrap_err()
                    .to_string()
            )
        );
    }
}

fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

#[test]
fn resume_phase_handler_maps_only_phases_resume_handles() {
    assert_eq!(
        resume_phase_handler("implement"),
        Some(ResumePhaseHandler::Implement)
    );
    assert_eq!(resume_phase_handler("fix"), Some(ResumePhaseHandler::Fix));
    assert_eq!(
        resume_phase_handler("test"),
        Some(ResumePhaseHandler::TestOrAudit)
    );
    assert_eq!(
        resume_phase_handler("audit"),
        Some(ResumePhaseHandler::TestOrAudit)
    );
    assert_eq!(
        resume_phase_handler("converge"),
        Some(ResumePhaseHandler::Converge)
    );
    for phase in [
        "",
        "Test",
        "fix ",
        "review",
        "goal-backward",
        "boundary-widening",
    ] {
        assert_eq!(
            resume_phase_handler(phase),
            None,
            "{phase:?} must fail closed"
        );
    }
}

#[test]
fn bounded_results_fill_real_records_guarded_placement() {
    let fixture = super::super::dispatch::bounded_fill_fixture::build();
    let mut manifest = guarded_placement_manifest(&fixture.root);
    manifest.prompt = fixture.source.clone();
    manifest.task = fixture.task.clone();
    std::fs::write(&manifest.spec_path, &fixture.spec).unwrap();
    manifest.spec_sha256 = format!("{:x}", sha2::Sha256::digest(fixture.spec.as_bytes()));
    let receipt_path = manifest.receipt_path.as_ref().unwrap();
    std::fs::write(receipt_path, &fixture.receipt).unwrap();
    let filled = super::super::dispatch::validate_bounded_host_receipt(
        &manifest,
        fixture.prompt.as_bytes(),
        fixture.receipt.as_bytes(),
    )
    .unwrap();
    assert!(
        String::from_utf8_lossy(&filled).contains(&serde_json::to_string(&fixture.result).unwrap())
    );
    let mut repair = None;
    let placement_kind = std::cell::Cell::new(None);
    let mut placement = guarded_host_placement(
        &manifest,
        fixture.prompt.as_bytes(),
        &mut repair,
        &placement_kind,
    );
    placement(fixture.receipt.as_bytes()).unwrap();
    let written = std::fs::read_to_string(&fixture.source).unwrap();
    assert!(written.contains(&serde_json::to_string(&fixture.result).unwrap()));
    assert_eq!(
        std::fs::read(receipt_path).unwrap(),
        fixture.receipt.as_bytes()
    );
    let _ = &fixture.temp;
}

fn guarded_placement_manifest(root: &Path) -> dispatch::host_attempt_state::HostAttemptState {
    dispatch::host_attempt_state::HostAttemptState {
        attempt_id: "host_test".into(),
        worktree: root.to_path_buf(),
        prompt: root.join("prompt.md"),
        task: tid(1),
        phase: "test".into(),
        profile: "codex_stop_v1".into(),
        run_id: "run-1".into(),
        host: "codex".into(),
        mode: "host-subagent".into(),
        spec_path: root.join("attempt.spec.md"),
        spec_sha256: "0".repeat(64),
        receipt_path: Some(root.join("receipt.md")),
        log_path: root.join("attempt.log.md"),
        snapshot_path: root.join("snapshot.bak"),
        started_at: "2026-10-23T00:00:00.000Z".into(),
        model: String::new(),
        effort: None,
        tier: None,
        tier_source: None,
        override_reason: None,
        policy_applied: false,
        model_source: "default".into(),
        route_digest: None,
        prerequisite_refs: Vec::new(),
        failure_history: Vec::new(),
        observed_model: None,
        observed_effort: None,
        prompt_sha256: None,
        prompt_contract_sha256: None,
        receipt_sha256: None,
        log_sha256: None,
        snapshot_sha256: None,
        worktree_status_sha256: None,
        worktree_diff_sha256: None,
        receipt_format: Some(
            crate::commands::converge_check::phase_writeback::AUDIT_RECEIPT_FORMAT,
        ),
        open_head: None,
    }
}

#[test]
fn guarded_placement_render_validation_is_rejected_before_write() {
    let root = TempDir::new().unwrap();
    let manifest = guarded_placement_manifest(root.path());
    let mut repair = None;
    let placement_kind = std::cell::Cell::new(None);
    let mut placement = guarded_host_placement(
        &manifest,
        b"not a task prompt",
        &mut repair,
        &placement_kind,
    );
    let error = placement(b"invalid receipt").unwrap_err();

    assert_eq!(
        error.outcome,
        dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
    );
    assert!(!manifest.prompt.exists());
}

#[test]
fn guarded_placement_prompt_write_failure_is_may_have_written() {
    let root = TempDir::new().unwrap();
    let manifest = guarded_placement_manifest(root.path());
    std::fs::create_dir_all(&manifest.prompt).unwrap();
    let snapshot = b"# Plan\n\n## Test Results\n\n## Review Results\n";
    let receipt = format!(
        "### [{}] 2026-10-23\n\n**Verdict:** PASS\n**Evidence:** test evidence\n",
        tid(1)
    );
    let mut repair = None;
    let placement_kind = std::cell::Cell::new(None);
    let mut placement = guarded_host_placement(&manifest, snapshot, &mut repair, &placement_kind);
    let error = placement(receipt.as_bytes()).unwrap_err();

    assert_eq!(
        error.outcome,
        dispatch::run::HostAttemptPlacementOutcome::MayHaveWritten
    );
    assert!(!error.cause.is_empty());
    assert!(manifest.prompt.is_dir());
}

#[test]
fn guarded_host_close_places_derived_payload_from_the_sealed_snapshot() {
    let root = TempDir::new().unwrap();
    let task = tid(11);
    let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — guarded close probe\n\n## Test Results\n\n## Review Results\n"
        );
    let mut manifest = guarded_placement_manifest(root.path());
    manifest.task = task.clone();
    manifest.phase = "test".into();
    manifest.snapshot_sha256 = Some(digest(snapshot.as_bytes()));
    let original = format!(
            "\u{feff}### [{task}] 2026-10-27\n\nCommand: guarded tester\nResult: PASS\n**Verdict:** PASS\n"
        );
    let original_digest = digest(original.as_bytes());
    let mut repair = Some(super::super::format_repair::RepairInvocation {
        invocation_id: "guarded-probe".into(),
        next_round: 1,
    });
    let placement_kind = std::cell::Cell::new(None);
    let mut placement =
        guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &placement_kind);
    let result = placement(original.as_bytes());
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(digest(original.as_bytes()), original_digest);
    let written = std::fs::read(&manifest.prompt).unwrap();
    assert!(String::from_utf8_lossy(&written).contains("Evidence:"));
    drop(placement);

    let placement_kind = std::cell::Cell::new(None);
    let mut missing_evidence =
        guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &placement_kind);
    let error =
        missing_evidence(b"Command: guarded tester\nEvidence: result missing\n").unwrap_err();
    assert_eq!(
        error.outcome,
        dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
    );

    drop(missing_evidence);
    let bounded = snapshot.replace(
        "## Test Results",
        "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n\n## Test Results",
    );
    let placement_kind = std::cell::Cell::new(None);
    let mut bounded_placement =
        guarded_host_placement(&manifest, bounded.as_bytes(), &mut repair, &placement_kind);
    let error = bounded_placement(original.as_bytes()).unwrap_err();
    assert_eq!(
        error.outcome,
        dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
    );
    assert_eq!(
        std::fs::read(&manifest.prompt).unwrap(),
        written,
        "missing bounded proof must not alter the prompt"
    );
}

/// A coordinator path and a prompt with one AUDIT result for the shared judgment.
fn host_verdict_fixture(receipt: &str) -> (TempDir, PathBuf, PathBuf, String) {
    let root = TempDir::new().unwrap();
    let task = fixture_task_id();
    let scope = root.path().join(".dev/pipeline/verdict");
    fs::create_dir_all(&scope).unwrap();
    let prompt = root.path().join(".dev/plans/verdict.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(
        &prompt,
        format!(
            "# Verdict\n\n## Tasks\n\n- [ ] {task} — Work.\n\n## Review Results\n\n{receipt}\n"
        ),
    )
    .unwrap();
    (root, scope.join("coordinator.json"), prompt, task)
}

fn host_verdict_audit_receipt(task: &str, marker: &str) -> String {
    format!(
            "### [{task}] 2026-11-28\n<!-- AUDIT_REVIEW: {marker} -->\nPipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"attempt-1\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"cli\",\"premise_id\":\"parse\",\"premise_text\":\"parse evidence\",\"outcome\":\"pass\",\"findings\":[]}}]}}",
            "a".repeat(64),
            "b".repeat(40)
        )
}

fn host_verdict_state(task: &str) -> CoordinatorState {
    let mut state = CoordinatorState::new_legacy("verdict", "hash", task.to_string(), "audit");
    state.claim_attempt("attempt-1".into()).unwrap();
    state
}

fn host_verdict_judge(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    mode: AttemptCloseMode,
) -> PhaseVerdict {
    evaluate_phase_result(
        state,
        &PhaseResultInput {
            path,
            prompt,
            task,
            phase: "audit",
            dispatched: ExitCode::Success,
            missing_host_checkpoint: false,
            route_digest: None,
            mode,
            attempt_id: "attempt-1",
            dispatch_failure: None,
        },
    )
    .unwrap()
}

#[test]
fn host_verdict_shared_function_matches_routed_result() {
    for marker in ["CLEAR", "FINDINGS-OPEN"] {
        let task = fixture_task_id();
        let (_root, path, prompt, task) =
            host_verdict_fixture(&host_verdict_audit_receipt(&task, marker));
        let mut routed = host_verdict_state(&task);
        let mut host = host_verdict_state(&task);
        // A consumed host checkpoint has already ended the attempt.
        host.active_attempt = None;
        let routed_verdict =
            host_verdict_judge(&mut routed, &path, &prompt, &task, AttemptCloseMode::Routed);
        let host_verdict = host_verdict_judge(
            &mut host,
            &path,
            &prompt,
            &task,
            AttemptCloseMode::HostConsumed,
        );
        assert_eq!(routed_verdict, host_verdict, "{marker}");
        assert_eq!(
            routed_verdict == PhaseVerdict::Pass,
            marker == "CLEAR",
            "{marker}"
        );
        assert_eq!(routed.last_verified_evidence, host.last_verified_evidence);
        assert_eq!(routed.next_action, host.next_action);
        assert!(routed.active_attempt.is_none());
    }
}

#[test]
fn host_verdict_consume_and_judgment_are_one_write() {
    let task = fixture_task_id();
    let (_root, path, prompt, task) =
        host_verdict_fixture(&host_verdict_audit_receipt(&task, "CLEAR"));
    let mut state = host_verdict_state(&task);
    let mut writes = Vec::new();
    let verdict = host_consume_then_judge(
        &mut state,
        |state| {
            state.active_attempt = None;
            state.next_action = NextAction::ResumeTask {
                task_id: state.task_id.clone(),
                phase: "audit".into(),
            };
            Ok(())
        },
        |state| {
            let verdict =
                host_verdict_judge(state, &path, &prompt, &task, AttemptCloseMode::HostConsumed);
            host_judgment_follow_up(state, &task, "audit", verdict, true);
            Ok(Some(verdict))
        },
        |state| {
            writes.push(state.clone());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(verdict, Some(PhaseVerdict::Pass));
    assert_eq!(writes.len(), 1);
    assert!(!matches!(
        &writes[0].next_action,
        NextAction::ResumeTask { phase, .. } if phase == "audit"
    ));
    assert_eq!(
        writes[0].last_verified_evidence.as_deref(),
        Some("audit-verdict:pass")
    );

    let mut state = host_verdict_state(&task);
    let mut calls = 0;
    let refused = host_consume_then_judge(
        &mut state,
        |_| Ok(()),
        |_| Ok(None),
        |_| {
            calls += 1;
            Err("disk full".to_string())
        },
    );
    assert!(refused.is_err());
    assert_eq!(calls, 1);
}

#[test]
fn host_verdict_overwrites_same_phase_resume() {
    for (marker, phase) in [("CLEAR", "audit"), ("FINDINGS-OPEN", "audit")] {
        let task = fixture_task_id();
        let (_root, path, prompt, task) =
            host_verdict_fixture(&host_verdict_audit_receipt(&task, marker));
        let mut state = host_verdict_state(&task);
        state.active_attempt = None;
        state.next_action = NextAction::ResumeTask {
            task_id: task.clone(),
            phase: phase.into(),
        };
        let verdict = host_verdict_judge(
            &mut state,
            &path,
            &prompt,
            &task,
            AttemptCloseMode::HostConsumed,
        );
        host_judgment_follow_up(&mut state, &task, phase, verdict, true);
        assert!(
            !matches!(&state.next_action, NextAction::ResumeTask { phase: p, .. } if p == phase),
            "{marker}: {:?}",
            state.next_action
        );
    }
    assert_eq!(
        next_action_after_pass(&fixture_task_id(), "test", true),
        Some(NextAction::ResumeTask {
            task_id: fixture_task_id(),
            phase: "audit".into()
        })
    );
}

#[test]
fn unified_audit_dispatch_passing_test_converges_when_audit_is_not_required() {
    let task = fixture_task_id();
    assert_eq!(guarded_phase_list("test", false), ["test"]);
    assert_eq!(guarded_phase_list("test", true), ["test", "audit"]);
    assert_eq!(guarded_phase_list("audit", true), ["audit"]);
    assert_eq!(
        next_action_after_pass(&task, "test", false),
        Some(NextAction::StartTask {
            task_id: task.clone(),
            phase: "converge".into()
        })
    );

    let mut state = host_verdict_state(&task);
    state.phase = "test".into();
    state.active_attempt = None;
    host_judgment_follow_up(&mut state, &task, "test", PhaseVerdict::Pass, false);
    assert_eq!(state.phase, "converge");
    assert_eq!(
        state.next_action,
        NextAction::StartTask {
            task_id: task,
            phase: "converge".into()
        }
    );
}

#[test]
fn stop_vocabulary_usage_reason_uses_the_shared_mapping() {
    let blocked = |reason: &str| NextAction::Blocked {
        reason: reason.into(),
    };
    for (reason, expected) in [
        ("format-repair:test", None),
        ("format-repair-exhausted:test", Some("gal-defect")),
        ("executor-failure:audit", Some("gal-defect")),
        ("design-defect:gate", Some("design-defect")),
        ("retry-limit-exhausted", Some("retry-ceiling")),
        ("prompt-size-exceeded", Some("prompt-size-exceeded")),
        ("something-else", None),
    ] {
        assert_eq!(
            usage_stop_reason(Some(&blocked(reason))),
            expected,
            "{reason}"
        );
    }
    assert_eq!(
        usage_stop_reason(Some(&NextAction::AwaitOrchestrator {
            checkpoint_id: "checkpoint".into()
        })),
        None
    );
    assert_eq!(usage_stop_reason(Some(&NextAction::Complete)), None);
    assert_eq!(usage_stop_reason(None), None);
}

#[test]
fn pipeline_terminal_decisions() {
    for action in [
        NextAction::AwaitOrchestrator {
            checkpoint_id: "checkpoint".into(),
        },
        NextAction::RetryTask {
            task_id: fixture_task_id(),
            phase: "test".into(),
            attempt: 2,
        },
        NextAction::ResumeTask {
            task_id: fixture_task_id(),
            phase: "audit".into(),
        },
        NextAction::StartTask {
            task_id: fixture_task_id(),
            phase: "test".into(),
        },
    ] {
        assert_eq!(usage_stop_reason(Some(&action)), None, "{action:?}");
    }
    for reason in [
        "security-or-protected-path-finding",
        "boundary-violation",
        "boundary-widening-recheck-failed",
    ] {
        let expected = if reason.starts_with("security") {
            "security-protected-path"
        } else {
            "boundary-scope-decision"
        };
        assert_eq!(
            classify_blocked_reason(reason),
            BlockedReason::Stops(expected),
            "{reason}"
        );
    }
}

#[test]
fn blocked_reason_classification_is_exhaustive() {
    let literals = [
        "attempt-owner-unknown",
        "boundary-violation",
        "boundary-widening-recheck-failed",
        "design-defect:blocked",
        "entry-latch-pending",
        "executor-failure:fix",
        "format-repair-exhausted:test",
        "format-repair:test",
        "host-checkpoint-pending",
        "host-close:completed",
        "retry-limit-exhausted",
        "security-or-protected-path-finding",
    ];
    for reason in literals {
        let class = classify_blocked_reason(reason);
        assert_ne!(class, BlockedReason::Unlisted, "{reason}");
        if let BlockedReason::Stops(stop) = class {
            assert!(pipeline::stop_reason::is_stop_reason(stop), "{reason}");
        }
    }
    // Every literal written at a Blocked construction site must be listed above.
    for source in [
        include_str!("../pipeline_driver.rs"),
        include_str!("recovery_input.rs"),
        include_str!("continuation.rs"),
        include_str!("task_submit.rs"),
        include_str!("implement.rs"),
        include_str!("resend.rs"),
        include_str!("redispatch.rs"),
        include_str!("host_follow_up.rs"),
        include_str!("state_io.rs"),
        include_str!("evidence.rs"),
        include_str!("phase_dispatch.rs"),
        include_str!("retry_handoff.rs"),
        include_str!("custody.rs"),
        include_str!("entry.rs"),
        include_str!("../../../../pipeline/src/coordinator.rs"),
    ] {
        // A working tree with CRLF line endings must split at the same place as a LF one.
        let source = source.replace("\r\n", "\n");
        let product = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        for site in product.split("NextAction::Blocked {").skip(1) {
            let body = site.split('}').next().unwrap_or_default();
            if let Some(literal) = body
                .split_once("reason: \"")
                .and_then(|(_, rest)| rest.split_once('"'))
                .map(|(literal, _)| literal)
                .filter(|literal| !literal.contains('{'))
            {
                assert!(literals.contains(&literal), "{literal}");
            }
        }
    }
    assert_eq!(
        classify_blocked_reason("something-else"),
        BlockedReason::Unlisted
    );
}
#[test]
fn failure_kind_verdict_precedes_evidence() {
    use pipeline::failure_triage::FailureKind;
    let task = fixture_task_id();
    let broken = "Pipeline Evidence: {not json";
    for (result, phase, expected) in [
        (
            format!("Verdict: FAIL\n{broken}"),
            "test",
            FailureKind::Semantic,
        ),
        (
            format!("Verdict: blocked\n{broken}"),
            "test",
            FailureKind::Semantic,
        ),
        (
            format!("Verdict: PASS\n{broken}"),
            "test",
            FailureKind::Format,
        ),
        (broken.to_string(), "test", FailureKind::Format),
        (
            format!("Verdict: MAYBE\n{broken}"),
            "test",
            FailureKind::Format,
        ),
        (
            format!("<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\n{broken}"),
            "audit",
            FailureKind::Semantic,
        ),
        (
            format!("<!-- AUDIT_REVIEW: CLEAR -->\n{broken}"),
            "audit",
            FailureKind::Format,
        ),
        // A well-formed result that the judgment still fails is semantic.
        (
            host_verdict_audit_receipt(&task, "CLEAR"),
            "audit",
            FailureKind::Semantic,
        ),
    ] {
        assert_eq!(
            result_failure_kind(&result, phase, &task),
            Some(expected),
            "{result}"
        );
    }
}

#[test]
fn failure_kind_evidence_check_order() {
    let task = fixture_task_id();
    let valid = host_verdict_audit_receipt(&task, "CLEAR");
    let completed = "\"executor_terminal_state\":\"completed\"";
    let state = |value: &str| {
        valid.replace(
            completed,
            &format!("\"executor_terminal_state\":\"{value}\""),
        )
    };
    let bad_producer =
        |text: String| text.replace("\"producer\":\"AUDITOR\"", "\"producer\":\"NOBODY\"");
    let gate = |text: &str| structured_security_gate(text, "audit", &task);
    assert!(gate(&valid).is_ok());
    // The key set is checked before `executor_terminal_state`.
    let missing_key = state("timeout").replace(",\"requires_out_of_allowlist_fix\":false", "");
    assert_eq!(gate(&missing_key), Err(EvidenceRejection::Format));
    // `executor_terminal_state` is checked before every other field.
    for value in pipeline::phase_failure::REDISPATCHABLE_TERMINAL_STATES {
        assert_eq!(
            gate(&bad_producer(state(value))),
            Err(EvidenceRejection::Executor),
            "{value}"
        );
    }
    for value in ["workdir-escape", "workdir-changed"] {
        assert_eq!(
            gate(&bad_producer(state(value))),
            Err(EvidenceRejection::Unclassified),
            "{value}"
        );
    }
    assert_eq!(gate(&state("exploded")), Err(EvidenceRejection::Format));
    assert_eq!(
        gate(&bad_producer(valid.clone())),
        Err(EvidenceRejection::Format)
    );
    assert_eq!(gate("no evidence line"), Err(EvidenceRejection::Format));
    assert_eq!(
        gate(&format!("{valid}\n{valid}")),
        Err(EvidenceRejection::Format)
    );
    assert_eq!(
        gate("Pipeline Evidence: [1, 2]"),
        Err(EvidenceRejection::Format)
    );
}

#[test]
fn failure_kind_host_close_errors_map_to_kinds() {
    use super::super::dispatch::{rejected_host_placement, uncertain_host_placement};
    use dispatch::run::HostAttemptCloseError as Close;
    use pipeline::phase_failure::PhaseFailure;
    let rejected = Close::Placement(rejected_host_placement("bad receipt"));
    let uncertain = Close::Placement(uncertain_host_placement("prompt write failed"));
    assert_eq!(
        host_close_failure(&rejected, "test"),
        HostCloseFailure::Kind(PhaseFailure::Format)
    );
    assert_eq!(
        host_close_failure(&uncertain, "test"),
        HostCloseFailure::Kind(PhaseFailure::Unclassified)
    );
    assert_eq!(
        host_close_failure(&Close::NoWriteback, "fix"),
        HostCloseFailure::Kind(PhaseFailure::Executor)
    );
    assert_eq!(
        host_close_failure(&Close::NoWriteback, "implement"),
        HostCloseFailure::Kind(PhaseFailure::Unclassified)
    );
    for phase in ["test", "audit", "fix"] {
        assert_eq!(
            host_close_failure(&Close::WorkdirChanged, phase),
            HostCloseFailure::BoundaryRoute
        );
    }
    for error in [
        Close::Session,
        Close::ModelEvidenceMissing,
        Close::ModelTierMismatch,
        Close::Lease,
        Close::Identity,
        Close::Claim,
        Close::Mutex,
        Close::Log,
        Close::Receipt,
        Close::Prompt,
        Close::Cleanup,
        Close::PlacedNotPublished,
        Close::Manifest,
        Close::Publish,
    ] {
        for phase in ["test", "audit", "fix", "implement"] {
            assert_eq!(
                host_close_failure(&error, phase),
                HostCloseFailure::Kind(PhaseFailure::Unclassified),
                "{error:?} {phase}"
            );
        }
    }
    // A rejected placement takes the kind of the rejecting step.
    assert_eq!(
        host_resume_failure(&rejected, "test", Some(PhaseFailure::Executor)),
        HostCloseFailure::Kind(PhaseFailure::Executor)
    );
    assert_eq!(
        host_resume_failure(&rejected, "test", None),
        HostCloseFailure::Kind(PhaseFailure::Format)
    );
    assert_eq!(
        host_resume_failure(&uncertain, "test", Some(PhaseFailure::Format)),
        HostCloseFailure::Kind(PhaseFailure::Unclassified)
    );
}

#[test]
fn unified_audit_scope_recovery_of_an_older_attempt_stops_without_format_repair() {
    use super::super::format_repair::RepairInvocation;
    use pipeline::phase_failure::PhaseFailure;
    let root = TempDir::new().unwrap();
    let task = tid(12);
    let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — older attempt\n\n## Test Results\n\n## Review Results\n"
        );
    let receipt = format!("### [{task}] 2026-12-02\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    let mut manifest = guarded_placement_manifest(root.path());
    manifest.task = task.clone();
    manifest.phase = "audit".into();
    manifest.receipt_format = None;
    let mut repair = Some(RepairInvocation {
        invocation_id: "older-attempt".into(),
        next_round: 1,
    });
    let kind = std::cell::Cell::new(None);
    let mut placement = guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &kind);
    let error = placement(receipt.as_bytes()).unwrap_err();
    drop(placement);
    assert_eq!(
        error.outcome,
        dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
    );
    assert!(
        format!("{error:?}")
            .contains(crate::commands::converge_check::phase_writeback::AUDIT_FORMAT_STALE),
        "{error:?}"
    );
    // The stop is no payload problem, so the format repair does not start again.
    assert_eq!(kind.take(), Some(PhaseFailure::Unclassified));
    assert_eq!(repair.as_ref().map(|r| r.next_round), Some(1));
    assert!(!manifest.prompt.exists());

    // An attempt that this binary opened keeps the format repair of a malformed receipt.
    manifest.receipt_format =
        Some(crate::commands::converge_check::phase_writeback::AUDIT_RECEIPT_FORMAT);
    let kind = std::cell::Cell::new(None);
    let mut current = guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &kind);
    assert!(current(receipt.as_bytes()).is_err());
    drop(current);
    assert_eq!(kind.take(), Some(PhaseFailure::Format));
}

#[test]
fn failure_kind_host_placement_step_kinds() {
    use super::super::format_repair::RepairInvocation;
    use pipeline::phase_failure::PhaseFailure;
    let root = TempDir::new().unwrap();
    let task = tid(11);
    let snapshot = format!(
        "# Plan\n\n## Tasks\n\n- [ ] {task} — step kinds\n\n## Test Results\n\n## Review Results\n"
    );
    let mut manifest = guarded_placement_manifest(root.path());
    manifest.task = task.clone();
    let step_kind = |repair: Option<u8>, snapshot: &str, receipt: &[u8]| {
        let mut repair = repair.map(|next_round| RepairInvocation {
            invocation_id: "step-kinds".into(),
            next_round,
        });
        let kind = std::cell::Cell::new(None);
        let mut placement =
            guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &kind);
        assert!(placement(receipt).is_err());
        drop(placement);
        kind.take()
    };
    assert_eq!(
        step_kind(
            Some(1),
            &snapshot,
            b"Command: one\nResult: PASS\nCommand: two\nResult: PASS\n"
        ),
        Some(PhaseFailure::Format)
    );
    assert_eq!(
        step_kind(
            Some(3),
            &snapshot,
            b"\xef\xbb\xbfCommand: cargo test\r\nResult: PASS\r\n"
        ),
        Some(PhaseFailure::RepairRoundsExhausted)
    );
    assert_eq!(
        step_kind(None, &snapshot, b"invalid receipt"),
        Some(PhaseFailure::Format)
    );

    // The observation step keeps the kind of its typed rejection.
    let raw = host_verdict_audit_receipt(&task, "CLEAR").replace("AUDITOR", "TESTER");
    let value: Value = serde_json::from_str(
        raw.lines()
            .find_map(|line| line.strip_prefix("Pipeline Evidence:"))
            .unwrap(),
    )
    .unwrap();
    let capture = |attempt: &str| PhaseEvidenceCapture {
        run_id: "run-1".into(),
        task: task.clone(),
        phase: "test".into(),
        attempt: attempt.into(),
        prompt_sha256: "a".repeat(64),
        head_sha: "b".repeat(40),
        membership: None,
        snapshots: std::collections::BTreeMap::new(),
        workdir_observation_store: None,
    };
    let kind = |attempt: &str, raw: &str| {
        capture(attempt)
            .validate_criteria(&value, raw)
            .unwrap_err()
            .kind
    };
    assert_eq!(kind("attempt-2", &raw), PhaseFailure::Executor);
    assert_eq!(kind("attempt-1", &raw), PhaseFailure::Unclassified);
    assert_eq!(kind("attempt-1", "no evidence"), PhaseFailure::Format);
}

#[test]
fn failure_kind_safety_flags_precede_kind() {
    let task = fixture_task_id();
    let unmarked =
        host_verdict_audit_receipt(&task, "CLEAR").replace("<!-- AUDIT_REVIEW: CLEAR -->\n", "");
    for (receipt, safety_flag, kind) in [
        (
            unmarked.replace("\"security_gate\":\"pass\"", "\"security_gate\":\"fail\""),
            true,
            None,
        ),
        (
            unmarked.clone(),
            false,
            Some(pipeline::failure_triage::FailureKind::Format),
        ),
    ] {
        let (_root, path, prompt, task) = host_verdict_fixture(&receipt);
        let mut state = host_verdict_state(&task);
        let judgment = judge_phase_result(
            &mut state,
            &PhaseResultInput {
                path: &path,
                prompt: &prompt,
                task: &task,
                phase: "audit",
                dispatched: ExitCode::Success,
                missing_host_checkpoint: false,
                route_digest: None,
                mode: AttemptCloseMode::Routed,
                attempt_id: "attempt-1",
                dispatch_failure: None,
            },
        )
        .unwrap();
        assert_eq!(judgment.safety_flag, safety_flag, "{receipt}");
        assert_eq!(judgment.kind, kind, "{receipt}");
        assert_eq!(
            judgment.verdict == PhaseVerdict::SecurityOrProtectedPath,
            safety_flag
        );
    }
}

fn format_resend_record<'a>(attempt_id: &'a str, task: &'a str) -> ResendRecord<'a> {
    ResendRecord {
        attempt_id,
        kind: FORMAT_RESEND_KIND,
        task,
        phase: "test",
        attempt_log: None,
        terminal_state: Some("completed".into()),
        fix_fingerprint: None,
    }
}

#[test]
fn format_resend_record_count_ignores_payload_files() {
    let root = TempDir::new().unwrap();
    let task = fixture_task_id();
    let dir = root.path().join("archive");
    write_resend_record(
        &dir,
        &format_resend_record("attempt-1", &task),
        Some(b"one"),
    )
    .unwrap();
    write_resend_record(&dir, &format_resend_record("attempt-1", &task), None).unwrap();
    write_resend_record(
        &dir,
        &format_resend_record("attempt-2", &task),
        Some(b"two"),
    )
    .unwrap();
    fs::write(dir.join("9.payload"), b"stray payload").unwrap();
    assert_eq!(resend_record_count(&dir, false), 3);
    assert_eq!(resend_record_count(&dir, true), 2);
    assert_eq!(resend_record_count(&root.path().join("missing"), true), 0);
}

#[test]
fn format_resend_record_has_the_closed_key_set() {
    let root = TempDir::new().unwrap();
    let task = fixture_task_id();
    let dir = root.path().join("archive");
    let path = write_resend_record(
        &dir,
        &format_resend_record("attempt-1", &task),
        Some(b"payload"),
    )
    .unwrap();
    let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let keys: std::collections::BTreeSet<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, RESEND_RECORD_KEYS.into_iter().collect());
    assert_eq!(value["fix_fingerprint"], Value::Null);
    assert_eq!(value["attempt_log"], Value::Null);
    assert_eq!(value["kind"], "format-resend");
    assert_eq!(value["payload_bytes"], 7);
    assert_eq!(fs::read(dir.join("1.payload")).unwrap(), b"payload");
    assert_eq!(
        resend_archive_dir(
            &root.path().join(".dev/pipeline/scope/coordinator.json"),
            &task,
            FORMAT_RESEND_KIND,
            "test",
            0
        ),
        root.path()
            .join(".dev/pipeline/scope")
            .join(&task)
            .join("format-resend/test/attempt-1")
    );
}

#[test]
fn format_resend_host_rejection_action_is_decided_by_kind() {
    use pipeline::phase_failure::PhaseFailure;
    let format = HostCloseFailure::Kind(PhaseFailure::Format);
    for count in [0, 1] {
        assert_eq!(
            host_rejection_action(&format, count, "test"),
            HostRejectionAction::WriteRecord
        );
    }
    assert_eq!(
        host_rejection_action(&format, 2, "test"),
        HostRejectionAction::Stop("format-repair:test".into())
    );
    assert_eq!(
        host_rejection_action(
            &HostCloseFailure::Kind(PhaseFailure::RepairRoundsExhausted),
            0,
            "audit"
        ),
        HostRejectionAction::Stop("format-repair-exhausted:audit".into())
    );
    for kind in [
        HostCloseFailure::Kind(PhaseFailure::Unclassified),
        HostCloseFailure::BoundaryRoute,
    ] {
        assert_eq!(
            host_rejection_action(&kind, 0, "test"),
            HostRejectionAction::None
        );
    }
}

#[test]
fn format_resend_seq_is_count_plus_one() {
    let root = TempDir::new().unwrap();
    let task = fixture_task_id();
    let dir = root.path().join("archive");
    let first = write_resend_record(&dir, &format_resend_record("attempt-1", &task), None).unwrap();
    let second =
        write_resend_record(&dir, &format_resend_record("attempt-2", &task), None).unwrap();
    assert_eq!(first, dir.join("1.record.json"));
    assert_eq!(second, dir.join("2.record.json"));
    // A record whose file name already exists fails and keeps the old bytes.
    fs::remove_file(&first).unwrap();
    let kept = fs::read(&second).unwrap();
    assert!(write_resend_record(&dir, &format_resend_record("attempt-3", &task), None).is_err());
    assert_eq!(fs::read(&second).unwrap(), kept);
}

#[test]
fn executor_redispatch_backfill_requires_dead_owner_and_no_record() {
    use AttemptOwnership::{Dead, Live, Unknown};
    assert!(backfill_applies(Dead, false, false, false));
    assert!(!backfill_applies(Unknown, false, false, false));
    assert!(!backfill_applies(Live, false, false, false));
    assert!(!backfill_applies(Dead, true, false, false));
    assert!(!backfill_applies(Dead, false, true, false));
    let root = TempDir::new().unwrap();
    let task = fixture_task_id();
    let coordinator = root.path().join("scope/coordinator.json");
    assert!(!attempt_has_record(
        &coordinator,
        &task,
        "test",
        0,
        "attempt-1"
    ));
    for kind in [FORMAT_RESEND_KIND, EXECUTOR_REDISPATCH_KIND] {
        let dir = resend_archive_dir(&coordinator, &task, kind, "test", 0);
        let id = format!("attempt-{kind}");
        write_resend_record(&dir, &format_resend_record(&id, &task), None).unwrap();
        assert!(attempt_has_record(&coordinator, &task, "test", 0, &id));
    }
    assert!(!attempt_has_record(
        &coordinator,
        &task,
        "test",
        0,
        "attempt-1"
    ));
}

#[test]
fn executor_redispatch_backfill_redispatches_only_with_proof() {
    for custody in [false, true] {
        for windows in [false, true] {
            assert!(backfill_redispatch_allowed(true, custody, windows));
        }
    }
    assert!(backfill_redispatch_allowed(false, true, true));
    assert!(!backfill_redispatch_allowed(false, false, true));
    assert!(!backfill_redispatch_allowed(false, true, false));
    assert!(!backfill_redispatch_allowed(false, false, false));
}

fn backfill_fixture(root: &Path) -> (PathBuf, CoordinatorState) {
    let task = fixture_task_id();
    let coordinator = root.join("scope/coordinator.json");
    fs::create_dir_all(coordinator.parent().unwrap()).unwrap();
    let mut state = CoordinatorState::new_legacy("scope", "a".repeat(64), task, "test");
    state.claim_attempt("dead-attempt".into()).unwrap();
    state.bind_process(999_999, None).unwrap();
    (coordinator, state)
}

#[test]
fn executor_redispatch_backfill_without_proof_records_then_refuses() {
    let root = TempDir::new().unwrap();
    let (coordinator, mut state) = backfill_fixture(root.path());
    let attempt = state.active_attempt.clone().unwrap();
    let error =
        backfill_dead_attempt(&coordinator, &mut state, &attempt, None, true, false).unwrap_err();
    assert!(error.contains("attempt-owner-unknown"), "{error}");
    assert!(state.active_attempt.is_some());
    assert!(!coordinator.exists());
    let dir = resend_archive_dir(
        &coordinator,
        &state.task_id,
        EXECUTOR_REDISPATCH_KIND,
        "test",
        0,
    );
    assert_eq!(resend_record_count(&dir, true), 1);
    let record: Value =
        serde_json::from_slice(&fs::read(dir.join("1.record.json")).unwrap()).unwrap();
    assert_eq!(record["terminal_state"], "owner-dead");
    assert_eq!(record["payload_bytes"], 0);
}

#[test]
fn executor_redispatch_completed_log_is_never_backfilled() {
    assert!(!backfill_applies(
        AttemptOwnership::Dead,
        false,
        false,
        true
    ));
}

#[test]
fn executor_redispatch_backfill_state_without_log_is_owner_dead() {
    assert_eq!(backfill_terminal_state(None), "owner-dead");
    assert_eq!(backfill_terminal_state(Some("timeout")), "timeout");
}

#[test]
fn executor_redispatch_host_rejection_action_for_executor_kind() {
    use pipeline::phase_failure::PhaseFailure;
    let executor = HostCloseFailure::Kind(PhaseFailure::Executor);
    for count in [0, 1] {
        assert_eq!(
            host_rejection_action(&executor, count, "test"),
            HostRejectionAction::WriteRecord
        );
    }
    assert_eq!(
        host_rejection_action(&executor, 2, "test"),
        HostRejectionAction::Stop("executor-failure:test".into())
    );
}

#[test]
fn executor_redispatch_owner_dead_is_not_redispatchable() {
    assert!(!pipeline::phase_failure::REDISPATCHABLE_TERMINAL_STATES
        .contains(&OWNER_DEAD_TERMINAL_STATE));
}

#[test]
fn executor_redispatch_backfill_at_budget_stops() {
    use pipeline::failure_triage::FailureDisposition;
    assert_eq!(
        backfill_disposition(1),
        FailureDisposition::ExecutorRedispatchSameRole
    );
    assert_eq!(
        backfill_disposition(2),
        FailureDisposition::ExecutorFailureStop
    );
}

#[test]
fn unified_prompt_size_only_a_lone_size_failure_lets_a_resumed_converge_go_on() {
    let receipt = |rows: &[(&str, &str)]| {
        let mut text = String::from(
            "overall: fail\n\n| check | state | command | summary |\n| --- | --- | --- | --- |\n",
        );
        for (name, state) in rows {
            text.push_str(&format!("| {name} | {state} | — | detail |\n"));
        }
        text
    };
    let alone = receipt(&[
        ("tasks", "pass"),
        ("advice", "advisory"),
        ("prompt-size", "fail"),
    ]);
    assert!(super::preflight_fails_only_prompt_size(&alone));
    for rows in [
        &[("prompt-size", "fail"), ("workflow-not-done", "fail")][..],
        &[("wrong-plan-guard", "not-run"), ("prompt-size", "fail")],
        &[("workflow-not-done", "fail"), ("prompt-size", "pass")],
        &[("prompt-size", "pass")],
        &[],
    ] {
        assert!(
            !super::preflight_fails_only_prompt_size(&receipt(rows)),
            "{rows:?}"
        );
    }
}

#[test]
fn unified_prompt_size_a_resumed_converge_stops_with_the_size_reason() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let repo = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let task = fixture_task_id();
    let write = |path: &str, body: &str| {
        let target = repo.path().join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, body).unwrap();
    };
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(repo.path())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=no-hooks-here",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    let probe = task.replacen('T', "TP", 1);
    let prompt_body = |workflow: &str| {
        let body = format!(
                "# Plan Prompt: Size\n\n## Tasks\n\n- [ ] {task} — Task goal description.\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `src/size.rs`\n  - Change: Close the task.\n  - Acceptance: The task closes.\n\n## Status\n\nWorkflow: {workflow}\nCurrent Task: {task}\nTask Final Commit: —\n\n## Review Results\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | cargo test -p gal-cli size | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | unit | Size probe | {task} |\n\n## Debug Log\n\n"
            );
        let padding = super::super::prompt_check::PROMPT_RUNTIME_LIMIT + 1 - body.len();
        body + &"x".repeat(padding)
    };
    let prompt = ".dev/plans/size.prompt.md";
    write(".gitignore", ".dev/pipeline/\n");
    write(
        ".dev/state.md",
        "# State\n\n| size | .dev/plans/size.prompt.md |\n",
    );
    write(".dev/plans/size.md", "# Plan: Size\n");
    write(prompt, &prompt_body("IMPLEMENT"));
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);

    let root = repo.path().join(".dev/pipeline/size");
    std::fs::create_dir_all(&root).unwrap();
    let coordinator = root.join("coordinator.json");
    let converge_receipt = root.join(format!("{task}-converge.receipt.md"));
    let worktree = std::fs::canonicalize(repo.path()).unwrap();
    let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    let binding = super::coordinator_execution_binding("size", &worktree, &executable).unwrap();
    let arrange = |workflow: &str| {
        write(prompt, &prompt_body(workflow));
        let hash = super::digest(&std::fs::read(repo.path().join(prompt)).unwrap());
        let mut state = CoordinatorState::new_legacy("size", &hash, &task, "converge");
        state.profile = ContinuationProfile::CodexStopV1;
        state.guarded_entry(binding.clone()).unwrap();
        state.revision = 1;
        state.next_action = NextAction::StartTask {
            task_id: task.clone(),
            phase: "converge".into(),
        };
        std::fs::write(&coordinator, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
        let _ = std::fs::remove_file(&converge_receipt);
    };
    let resume = || {
        let args = [
            "pipeline",
            "--require-codex-stop-v1",
            prompt,
            "--resume",
            "--task",
            &task,
            "--phase",
            "converge",
        ]
        .map(str::to_owned);
        let exit = super::cmd_pipeline(&args);
        let state: CoordinatorState =
            serde_json::from_slice(&std::fs::read(&coordinator).unwrap()).unwrap();
        let preflight: String = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("resume-preflight-")
            })
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect();
        (exit, state, preflight)
    };
    let saved: Vec<_> = ["HOME", "USERPROFILE"]
        .map(|name| (name, std::env::var_os(name)))
        .into();
    let old = std::env::current_dir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("USERPROFILE", home.path());
    std::env::set_current_dir(repo.path()).unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Another failed preflight row keeps the stop of the entry latch.
        arrange("DONE");
        let (exit, state, preflight) = resume();
        assert_ne!(exit, super::ExitCode::Success);
        assert!(preflight.contains("| prompt-size | fail |"), "{preflight}");
        assert!(!converge_receipt.exists(), "{preflight}");
        assert!(
            !matches!(state.next_action, NextAction::Blocked { .. }),
            "{state:?}"
        );
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("resume-preflight-")
            {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }

        arrange("IMPLEMENT");
        let (exit, state, preflight) = resume();
        assert_ne!(exit, super::ExitCode::Success);
        assert!(preflight.contains("overall: fail"), "{preflight}");
        let receipt = std::fs::read_to_string(&converge_receipt)
            .unwrap_or_else(|error| panic!("{error}: {preflight}"));
        assert!(
            receipt.contains("overall: fail")
                && receipt.contains("human-required reason prompt-size-exceeded"),
            "{receipt}"
        );
        assert_eq!(
            state.next_action,
            NextAction::Blocked {
                reason: "prompt-size-exceeded".into()
            },
            "{preflight}"
        );
    }));
    std::env::set_current_dir(old).unwrap();
    for (name, value) in saved {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn report_lifecycle_driver_records_the_terminal_without_archiving() {
    use super::super::report_capture::{associate_run, request_terminal_archive, ArchiveIdentity};
    let blocked = |reason: &str| NextAction::Blocked {
        reason: reason.into(),
    };
    let design = blocked("design-defect:gate=contract");
    assert_eq!(final_outcome(Some(&design), true), Some("design-defect"));
    assert_eq!(final_outcome(Some(&design), false), None);
    assert_eq!(
        final_outcome(Some(&NextAction::Complete), false),
        Some("goal-verified")
    );
    for resumable in [
        "retry-limit-exhausted",
        "executor-failure:test",
        "format-repair:test",
        "security-or-protected-path-finding",
    ] {
        assert_eq!(final_outcome(Some(&blocked(resumable)), true), None);
    }

    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
    let prompt = root.join(".dev/plans/driver.prompt.md");
    std::fs::write(&prompt, "# Driver\n").unwrap();
    let receipt = root.join(".dev/pipeline/driver/preflight.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, "run_id: driver-run\n").unwrap();
    let common = pipeline::support::git_dir::git_common_dir_in(&root).unwrap();
    associate_run(&common, &receipt, "driver-run", "op-00000000000000d1").unwrap();

    let recorded = || {
        pipeline::report::EvidenceStore::open(&common)
            .unwrap()
            .read("driver-run", "pipeline-terminal")
    };
    // Without a handback receipt of the same decision the driver records nothing.
    record_final_outcome(&root, &prompt, "driver-run", "design-defect");
    assert!(recorded().is_err());
    let handback = receipt.with_file_name("pipeline-handback-check.receipt.md");
    let observe = |run: &str, event_id: &str, text: &str| {
        let content = serde_json::json!({"request":{"command":"pipeline-handback-check"},
                "detail":{"receipt_text":text}});
        pipeline::report::EvidenceStore::open(&common)
            .unwrap()
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: event_id.into(),
                operation_id: "op-00000000000000d2".into(),
                run_id: run.into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "pipeline".into(),
                source_kind: "transition".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: pipeline::usage::digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    };
    std::fs::write(&handback, "decision: continue\n").unwrap();
    observe("driver-run", "continued", "decision: continue\n");
    record_final_outcome(&root, &prompt, "driver-run", "design-defect");
    assert!(recorded().is_err());
    // A receipt that only another run observed does not belong to this run.
    std::fs::write(&handback, "decision: design-defect\n").unwrap();
    observe("earlier-run", "earlier", "decision: design-defect\n");
    record_final_outcome(&root, &prompt, "driver-run", "design-defect");
    assert!(recorded().is_err());
    observe("driver-run", "stopped", "decision: design-defect\n");
    record_final_outcome(&root, &prompt, "driver-run", "design-defect");
    assert_eq!(recorded().unwrap().content["outcome"], "design-defect");
    let evidences = root.join(".dev/reports/evidences");
    assert!(!evidences.exists());
    assert!(receipt.exists());

    // The archive did not follow the record, so it is requested.
    let identity = ArchiveIdentity::Run("driver-run".into());
    let (archive, cleanup) = request_terminal_archive(&root, &prompt, &identity, false).unwrap();
    assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
    assert!(archive.path.is_file());
    assert!(!receipt.exists());
    assert_eq!(std::fs::read_dir(&evidences).unwrap().count(), 1);
}

#[test]
fn abandon_routed_custody_owner_reclaim_and_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let scope_dir = root.join(".dev/pipeline/custody");
    std::fs::create_dir_all(&scope_dir).unwrap();

    // Acquire writes owner and Drop cleans both owner and directory.
    let custody = OperationCustody::acquire(&root, "custody").unwrap();
    let owner_path = scope_dir.join(".operation-custody/owner");
    assert!(owner_path.is_file());
    let owner_text = fs::read_to_string(&owner_path).unwrap();
    assert!(owner_text.contains(&format!("pid={}", std::process::id())));
    drop(custody);
    assert!(!scope_dir.join(".operation-custody").exists());

    // Missing or malformed owner is refused by acquire_or_reclaim_stale.
    fs::create_dir(scope_dir.join(".operation-custody")).unwrap();
    assert!(OperationCustody::acquire_or_reclaim_stale(&root, "custody").is_err());
    fs::write(&owner_path, "pid=notanumber\nbirth=none\n").unwrap();
    assert!(OperationCustody::acquire_or_reclaim_stale(&root, "custody").is_err());

    // Live owner is refused.
    let self_birth = dispatch::dispatch::process_birth_identity(std::process::id())
        .unwrap_or_else(|| "none".into());
    fs::write(
        &owner_path,
        format!("pid={}\nbirth={self_birth}\n", std::process::id()),
    )
    .unwrap();
    assert!(OperationCustody::acquire_or_reclaim_stale(&root, "custody").is_err());

    // Dead owner is reclaimed and replaced with current owner; concurrent reclaimer refuses.
    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit 0"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let dead_pid = child.id();
    let _ = child.wait().unwrap();
    fs::write(&owner_path, format!("pid={dead_pid}\nbirth=none\n")).unwrap();

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let root_c = root.clone();
        let barrier_c = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier_c.wait();
            let res = OperationCustody::acquire_or_reclaim_stale(&root_c, "custody");
            std::thread::sleep(std::time::Duration::from_millis(80));
            res.is_ok()
        }));
    }
    let outcomes: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(outcomes.iter().filter(|ok| **ok).count(), 1, "{outcomes:?}");
    assert_eq!(
        outcomes.iter().filter(|ok| !**ok).count(),
        1,
        "{outcomes:?}"
    );
    assert!(!scope_dir.join(".operation-custody").exists());
}

#[test]
fn abandon_routed_custody_inspect_changes_nothing_until_reclaim() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let scope_dir = root.join(".dev/pipeline/inspect");
    let custody_dir = scope_dir.join(".operation-custody");
    std::fs::create_dir_all(&custody_dir).unwrap();
    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit 0"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let dead_pid = child.id();
    let _ = child.wait().unwrap();
    let owner_path = custody_dir.join("owner");
    let owner = format!("pid={dead_pid}\nbirth=none\n");
    fs::write(&owner_path, &owner).unwrap();

    // Inspection and dropping it leave the stale custody in place.
    let inspection = OperationCustody::inspect_stale(&root, "inspect").unwrap();
    assert_eq!(inspection.previous_owner(), Some(owner.as_str()));
    drop(inspection);
    assert_eq!(fs::read_to_string(&owner_path).unwrap(), owner);

    // An owner record that changed after inspection is not deleted.
    let inspection = OperationCustody::inspect_stale(&root, "inspect").unwrap();
    let changed = format!("pid={dead_pid}\nbirth=other\n");
    fs::write(&owner_path, &changed).unwrap();
    assert!(inspection.reclaim().is_err());
    assert_eq!(fs::read_to_string(&owner_path).unwrap(), changed);

    // Reclaim replaces the stale owner with this process.
    fs::write(&owner_path, &owner).unwrap();
    let inspection = OperationCustody::inspect_stale(&root, "inspect").unwrap();
    let custody = inspection.reclaim().unwrap();
    assert!(fs::read_to_string(&owner_path)
        .unwrap()
        .contains(&format!("pid={}", std::process::id())));
    drop(custody);
    assert!(!custody_dir.exists());
}

#[test]
fn abandon_routed_custody_owner_write_failure_leaves_no_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let custody_dir = root.join(".dev/pipeline/ownerfail/.operation-custody");

    super::fail_next_custody_owner_write();
    assert!(OperationCustody::acquire(&root, "ownerfail").is_err());
    assert!(!custody_dir.exists());

    super::fail_next_custody_owner_write();
    assert!(OperationCustody::inspect_stale(&root, "ownerfail")
        .unwrap()
        .reclaim()
        .is_err());
    assert!(!custody_dir.exists());

    // The injected failure is one-shot.
    let custody = OperationCustody::acquire(&root, "ownerfail").unwrap();
    assert!(custody_dir.join("owner").is_file());
    drop(custody);
}

use crate::commands::dispatch::operation_binding_tests::{
    closing_state, read_terminal, RecoveryFixture,
};
use crate::commands::dispatch::run_task_regressions;
use gal_engine::ExitCode;
use pipeline::support::receipt_path::resolve_receipt_path;
use test_engine::operation_record::{
    build_operation_claim, build_operation_result, build_operation_started,
    build_operation_terminal, classify_recovery_terminal, operation_sha256, parse_operation_claim,
    parse_operation_result, parse_operation_started, parse_operation_terminal,
    verify_recovery_binding, RECOVERY_CLAIM_WRITE_FAILURE, RECOVERY_STAGE_CONTROL,
};

#[test]
fn recovery_claim_write_error_retains_successor_and_stops_retry() {
    let fixture = RecoveryFixture::new();
    RECOVERY_CLAIM_WRITE_FAILURE.with(|fault| fault.set(true));
    super::verify_recovery_fixture(
        &std::fs::canonicalize(fixture.dir.path()).unwrap(),
        &fixture.evidence,
        &fixture.attempt,
        &fixture.task,
    );
    RECOVERY_CLAIM_WRITE_FAILURE.with(|fault| fault.set(false));
    let successor_path = fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .join(&fixture.attempt)
        .join("successor.json");
    let successor: serde_json::Value =
        serde_json::from_slice(&std::fs::read(successor_path).unwrap()).unwrap();
    let attempt = fixture
        .operation
        .parent()
        .unwrap()
        .join(successor["successor_attempt_id"].as_str().unwrap());
    assert_eq!(std::fs::read(attempt.join("claim.json")).unwrap(), b"");
    assert!(fixture
        .verify()
        .contains("recovery successor already exists"));
    let claim =
        parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
            .unwrap();
    let binding = &claim["binding"];
    let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
    assert!(run_task_regressions(
        &root,
        &root.join(".dev/plans/fixture.prompt.md"),
        &fixture.task,
        binding["run_id"].as_str().unwrap(),
        binding["execution_binding_sha256"].as_str().unwrap(),
        None,
        None
    )
    .is_err());
}

#[test]
fn recovery_publication_stages_stop_without_mutating_predecessor() {
    for stage in [
        "successor claim saved",
        "coordinator persisted",
        "attempt claim saved",
        "process spawned",
        "started record saved",
        "output files written",
        "result saved",
        "terminal saved",
    ] {
        let fixture = RecoveryFixture::new();
        let names = [
            "claim.json",
            "result.json",
            "terminal.json",
            "stdout.out",
            "stderr.out",
        ];
        let before: Vec<_> = names
            .iter()
            .map(|name| std::fs::read(fixture.operation.join(name)).unwrap())
            .collect();
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let launches = std::thread::scope(|scope| {
            let fixture = &fixture;
            let owner = scope.spawn(move || {
                RECOVERY_STAGE_CONTROL
                    .with(|control| *control.borrow_mut() = Some((stage, reached_tx, release_rx)));
                super::verify_recovery_fixture(
                    &std::fs::canonicalize(fixture.dir.path()).unwrap(),
                    &fixture.evidence,
                    &fixture.attempt,
                    &fixture.task,
                );
            });
            let mut launches = 0;
            loop {
                let observed = reached_rx
                    .recv_timeout(std::time::Duration::from_secs(120))
                    .unwrap();
                if observed == "process spawned" {
                    launches += 1;
                }
                if observed == stage {
                    break;
                }
            }
            release_tx.send(true).unwrap();
            owner.join().unwrap();
            launches
        });
        for (name, bytes) in names.iter().zip(before) {
            assert_eq!(std::fs::read(fixture.operation.join(name)).unwrap(), bytes);
        }
        assert!(fixture
            .verify()
            .contains("recovery successor already exists"));
        let successor_path = fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .join(&fixture.attempt)
            .join("successor.json");
        let successor: serde_json::Value =
            serde_json::from_slice(&std::fs::read(successor_path).unwrap()).unwrap();
        let attempt = fixture
            .operation
            .parent()
            .unwrap()
            .join(successor["successor_attempt_id"].as_str().unwrap());
        let index = [
            "successor claim saved",
            "coordinator persisted",
            "attempt claim saved",
            "process spawned",
            "started record saved",
            "output files written",
            "result saved",
            "terminal saved",
        ]
        .iter()
        .position(|value| *value == stage)
        .unwrap();
        for (name, first_stage) in [
            ("claim.json", 2),
            ("started.json", 4),
            ("result.json", 6),
            ("terminal.json", 7),
        ] {
            assert_eq!(
                attempt.join(name).exists(),
                index >= first_stage,
                "{stage}: {name}"
            );
        }
        let claim =
            parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
                .unwrap();
        let binding = &claim["binding"];
        let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
        let retry = run_task_regressions(
            &root,
            &root.join(".dev/plans/fixture.prompt.md"),
            &fixture.task,
            binding["run_id"].as_str().unwrap(),
            binding["execution_binding_sha256"].as_str().unwrap(),
            None,
            None,
        );
        assert!(retry.is_err(), "ordinary retry must stop at {stage}");
        println!("reached stage: {stage}; spawn callbacks: {launches}; retry stopped");
    }
}

#[test]
fn recovery_state_holds_open_envelope_with_published_terminal() {
    let (mut fixture, driver, state) = RecoveryFixture::build(true);
    let coordinator = std::fs::canonicalize(fixture.dir.path())
        .unwrap()
        .join(".dev/pipeline/fixture/coordinator.json");
    let stored = std::fs::read(&coordinator).unwrap();
    let closing = closing_state(&state);
    assert!(!fixture.operation.join("terminal.json").exists());
    let (reached_tx, reached_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (closing_ref, coordinator_ref) = (&closing, &coordinator);
    let outcome = std::thread::scope(|scope| {
        let owner = scope.spawn(move || {
            RECOVERY_STAGE_CONTROL.with(|control| {
                *control.borrow_mut() =
                    Some(("regression terminal published", reached_tx, release_rx))
            });
            super::publish_guarded_close(closing_ref, coordinator_ref, driver.unwrap(), "test")
        });
        let observed = reached_rx
            .recv_timeout(std::time::Duration::from_secs(120))
            .unwrap();
        assert_eq!(observed, "regression terminal published");
        assert_eq!(std::fs::read(&coordinator).unwrap(), stored);
        let terminal = read_terminal(&fixture);
        assert_eq!(
            terminal["driver_closure"],
            serde_json::json!({
                "driver_attempt": state.active_attempt,
                "closed_revision": closing.revision,
                "provider_not_launched": true
            })
        );
        release_tx.send(true).unwrap();
        owner.join().unwrap()
    });
    assert!(outcome.is_err());
    assert_eq!(std::fs::read(&coordinator).unwrap(), stored);
    let on_disk: pipeline::coordinator::CoordinatorState = serde_json::from_slice(&stored).unwrap();
    assert_eq!(on_disk.active_attempt, state.active_attempt);
    let claim =
        parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
            .unwrap();
    assert_eq!(
        claim["driver_attempt"],
        serde_json::to_value(&on_disk.active_attempt).unwrap()
    );
    fixture.set_outcome(RecoveryFixture::not_started());
    let output = fixture.verify();
    assert!(output.contains("terminal: NotStarted"), "{output}");
    assert!(output.contains("recovery successor created"), "{output}");
}

#[test]
fn recovery_refuses_the_normally_closed_envelope() {
    let (mut fixture, driver, state) = RecoveryFixture::build(true);
    let coordinator = std::fs::canonicalize(fixture.dir.path())
        .unwrap()
        .join(".dev/pipeline/fixture/coordinator.json");
    let closing = closing_state(&state);
    super::publish_guarded_close(&closing, &coordinator, driver.unwrap(), "test").unwrap();
    let stored: pipeline::coordinator::CoordinatorState =
        serde_json::from_slice(&std::fs::read(&coordinator).unwrap()).unwrap();
    assert!(stored.active_attempt.is_none());
    assert_eq!(stored.revision, closing.revision);
    assert_eq!(
        stored.next_action,
        pipeline::coordinator::NextAction::RetryTask {
            task_id: fixture.task.clone(),
            phase: "test".into(),
            attempt: 1,
        }
    );
    let terminal = read_terminal(&fixture);
    assert_eq!(
        terminal["driver_closure"]["closed_revision"],
        serde_json::json!(stored.revision)
    );
    assert_eq!(
        terminal["driver_closure"]["driver_attempt"],
        serde_json::to_value(&state.active_attempt).unwrap()
    );
    fixture.revision = stored.revision;
    fixture.set_outcome(RecoveryFixture::not_started());
    let output = fixture.verify();
    assert!(
        output.contains("recovery driver_attempt mismatch"),
        "{output}"
    );
    assert!(!output.contains("recovery successor created"), "{output}");
}

#[test]
fn recovery_envelope_stays_open_when_terminal_publication_fails() {
    let (fixture, driver, state) = RecoveryFixture::build(true);
    let coordinator = std::fs::canonicalize(fixture.dir.path())
        .unwrap()
        .join(".dev/pipeline/fixture/coordinator.json");
    let stored = std::fs::read(&coordinator).unwrap();
    std::fs::write(fixture.operation.join("terminal.json"), b"occupied").unwrap();
    let closing = closing_state(&state);
    let error =
        super::publish_guarded_close(&closing, &coordinator, driver.unwrap(), "test").unwrap_err();
    assert!(!error.is_empty());
    assert_eq!(std::fs::read(&coordinator).unwrap(), stored);
}

#[test]
fn recovery_verification_child() {
    if let Ok(root) = std::env::var("GAL_RECOVERY_FIXTURE_ROOT") {
        if std::env::var_os("GAL_TEST_RECOVERY_ENTRY").is_some() {
            std::env::set_current_dir(&root).unwrap();
            let args = vec![
                "pipeline".into(),
                ".dev/plans/fixture.prompt.md".into(),
                "--recover-attempt".into(),
                std::env::var("GAL_RECOVERY_FIXTURE_ATTEMPT").unwrap(),
                "--recovery-evidence".into(),
                std::env::var("GAL_RECOVERY_FIXTURE_EVIDENCE").unwrap(),
                "--task".into(),
                std::env::var("GAL_RECOVERY_FIXTURE_TASK").unwrap(),
                "--phase".into(),
                "test".into(),
            ];
            assert_eq!(
                super::cmd_guarded_pipeline_entry_inner(&args, &mut None, None, None),
                ExitCode::Error
            );
            return;
        }
        super::verify_recovery_fixture(
            &std::fs::canonicalize(root).unwrap(),
            &std::env::var("GAL_RECOVERY_FIXTURE_EVIDENCE").unwrap(),
            &std::env::var("GAL_RECOVERY_FIXTURE_ATTEMPT").unwrap(),
            &std::env::var("GAL_RECOVERY_FIXTURE_TASK").unwrap(),
        );
    }
}

#[test]
fn recovery_creates_one_lineage_claim_with_evidence_digest() {
    let fixture = RecoveryFixture::new();
    let original = std::fs::read(fixture.operation.join("claim.json")).unwrap();
    let request_digest = super::recovery_fixture_request_digest(
        &std::fs::canonicalize(fixture.dir.path()).unwrap(),
        &fixture.evidence,
        &fixture.attempt,
        &fixture.task,
    );
    let output = fixture.verify();
    assert!(output.contains("recovery successor created"), "{output}");
    let path = fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .join(&fixture.attempt)
        .join("successor.json");
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let fields = record.as_object().unwrap();
    assert_eq!(fields.len(), 10);
    assert_eq!(record["schema_version"], 1);
    assert_eq!(record["record_kind"], "successor_v1");
    assert_eq!(record["original_lineage_id"], fixture.attempt);
    assert_eq!(record["predecessor_attempt_id"], fixture.attempt);
    assert_eq!(record["request_sha256"], request_digest);
    assert_eq!(
        record["operation_key"],
        serde_json::from_slice::<serde_json::Value>(&original).unwrap()["operation_key"]
    );
    assert!(!record["successor_attempt_id"].as_str().unwrap().is_empty());
    assert_eq!(
        record["investigation_sha256"],
        operation_sha256(&std::fs::read(fixture.dir.path().join(&fixture.evidence)).unwrap())
    );
    assert_eq!(record["old_revision"], 0);
    assert_eq!(record["new_revision"], 1);
    assert_eq!(
        original,
        std::fs::read(fixture.operation.join("claim.json")).unwrap()
    );
    assert!(fixture
        .verify()
        .contains("recovery successor already exists"));
}

#[test]
fn recovery_checks_regression_records() {
    use pipeline::coordinator::{
        OperationRecoveryRequest, RecoveryOperationKind, RecoveryTerminalFact,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"recovery-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
    let source = root.join(".dev/plans/fixture.prompt.md");
    let task = format!("{}-{:02}", 'T', 1);
    std::fs::write(&source, format!("## Status\n\nTask Final Commit: {}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p recovery-fixture --lib`\n", "a".repeat(40))).unwrap();
    run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    let operations =
        root.join(resolve_receipt_path(Some(&source), Some(&task), "operations").unwrap());
    let key_dir = std::fs::read_dir(operations)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let attempt = std::fs::read_dir(key_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let claim = parse_operation_claim(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
    let binding = &claim["binding"];
    let request = OperationRecoveryRequest {
        expected_revision: 0,
        operation: RecoveryOperationKind::Regression,
        plan_scope: binding["plan_scope"].as_str().unwrap().into(),
        run_id: "run".into(),
        task_id: task,
        phase: "test".into(),
        predecessor_attempt_id: claim["attempt_id"].as_str().unwrap().into(),
        operation_key: claim["operation_key"].as_str().unwrap().into(),
        prompt_sha256: binding["prompt_sha256"].as_str().unwrap().into(),
        execution_binding_sha256: "binding".into(),
        commit: binding["commit"].as_str().unwrap().into(),
        recovery_evidence_sha256: String::new(),
    };
    assert!(verify_recovery_binding(&attempt, &request, &None).is_ok());
    for field in [
        "operation_key",
        "task_id",
        "run_id",
        "prompt_sha256",
        "execution_binding_sha256",
        "commit",
        "predecessor_attempt_id",
    ] {
        let mut value = serde_json::to_value(&request).unwrap();
        value[field] = "different".into();
        let changed: OperationRecoveryRequest = serde_json::from_value(value).unwrap();
        assert!(verify_recovery_binding(&attempt, &changed, &None)
            .unwrap_err()
            .contains(field));
    }
    let claim_bytes = std::fs::read(attempt.join("claim.json")).unwrap();
    let started_bytes = std::fs::read(attempt.join("started.json")).unwrap();
    let result_bytes = std::fs::read(attempt.join("result.json")).unwrap();
    let terminal_bytes = std::fs::read(attempt.join("terminal.json")).unwrap();
    for field in [
        "operation_key",
        "task_id",
        "run_id",
        "prompt_sha256",
        "execution_binding_sha256",
        "commit",
        "attempt_id",
        "original_lineage_id",
    ] {
        let mut altered = claim.clone();
        if matches!(
            field,
            "task_id" | "run_id" | "prompt_sha256" | "execution_binding_sha256" | "commit"
        ) {
            altered["binding"][field] = "different".into();
        } else {
            altered[field] = "different".into();
        }
        let altered_claim = build_operation_claim(&altered).unwrap();
        std::fs::write(attempt.join("claim.json"), &altered_claim).unwrap();
        let claim_hash = operation_sha256(&altered_claim);
        let mut started = parse_operation_started(&started_bytes).unwrap();
        let mut result = parse_operation_result(&result_bytes).unwrap();
        let mut terminal = parse_operation_terminal(&terminal_bytes).unwrap();
        for record in [&mut started, &mut result, &mut terminal] {
            for key in [
                "binding",
                "operation_key",
                "attempt_id",
                "original_lineage_id",
                "predecessor_attempt_id",
            ] {
                record[key] = altered[key].clone();
            }
            record["claim_sha256"] = claim_hash.clone().into();
        }
        let started = build_operation_started(&started).unwrap();
        std::fs::write(attempt.join("started.json"), &started).unwrap();
        let started_hash = operation_sha256(&started);
        result["started_sha256"] = started_hash.clone().into();
        terminal["started_sha256"] = started_hash.into();
        let result = build_operation_result(&result).unwrap();
        std::fs::write(attempt.join("result.json"), &result).unwrap();
        terminal["result_sha256"] = operation_sha256(&result).into();
        std::fs::write(
            attempt.join("terminal.json"),
            build_operation_terminal(&terminal).unwrap(),
        )
        .unwrap();
        assert!(
            verify_recovery_binding(&attempt, &request, &None).is_err(),
            "{field}"
        );
    }
    std::fs::write(attempt.join("claim.json"), &claim_bytes).unwrap();
    std::fs::write(attempt.join("started.json"), started_bytes).unwrap();
    std::fs::write(attempt.join("result.json"), result_bytes).unwrap();
    std::fs::write(attempt.join("terminal.json"), terminal_bytes).unwrap();
    let mut changed_claim = claim.clone();
    changed_claim["original_lineage_id"] = "different".into();
    std::fs::write(
        attempt.join("claim.json"),
        build_operation_claim(&changed_claim).unwrap(),
    )
    .unwrap();
    assert!(verify_recovery_binding(&attempt, &request, &None).is_err());
    changed_claim["schema_version"] = 0.into();
    std::fs::write(
        attempt.join("claim.json"),
        serde_json::to_vec(&changed_claim).unwrap(),
    )
    .unwrap();
    assert!(verify_recovery_binding(&attempt, &request, &None).is_err());
    std::fs::write(attempt.join("claim.json"), claim_bytes).unwrap();
    // This process recorded the claim, so it is the live owner. Only Linux
    // reads a process birth identity, and an owner without one is not alive.
    assert_eq!(claim["owner"]["pid"], u64::from(std::process::id()));
    assert_eq!(
        super::recovery_owner_alive(&claim["owner"]),
        cfg!(target_os = "linux")
    );
    let mut unknown_owner = claim["owner"].clone();
    unknown_owner["process_birth"] = serde_json::Value::Null;
    assert!(!super::recovery_owner_alive(&unknown_owner));
    assert!(classify_recovery_terminal(&attempt, true).is_err());
    let mut result =
        parse_operation_result(&std::fs::read(attempt.join("result.json")).unwrap()).unwrap();
    let mut terminal =
        parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap()).unwrap();
    for outcome in [
        serde_json::json!({"kind":"exited","code":1}),
        serde_json::json!({"kind":"exited","code":null}),
        serde_json::json!({"kind":"unknown","stage":"wait","error":"failed"}),
        serde_json::json!({"kind":"unknown","stage":"parent_death","error":"owner died"}),
        serde_json::json!({"kind":"unknown","stage":"death_observed","error":"process died"}),
        serde_json::json!({"kind":"unknown","stage":"cleanup","error":"unconfirmed"}),
    ] {
        result["outcome"] = outcome;
        let bytes = build_operation_result(&result).unwrap();
        std::fs::write(attempt.join("result.json"), &bytes).unwrap();
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        std::fs::write(
            attempt.join("terminal.json"),
            build_operation_terminal(&terminal).unwrap(),
        )
        .unwrap();
        assert!(classify_recovery_terminal(&attempt, false).is_err());
    }
    std::fs::remove_file(attempt.join("started.json")).unwrap();
    result["started_sha256"] = serde_json::Value::Null;
    terminal["started_sha256"] = serde_json::Value::Null;
    result["outcome"] = serde_json::json!({"kind":"terminated","reason":"start_evidence_rejected","cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":false}});
    let bytes = serde_json::to_vec(&result).unwrap();
    std::fs::write(attempt.join("result.json"), &bytes).unwrap();
    terminal["result_sha256"] = operation_sha256(&bytes).into();
    std::fs::write(
        attempt.join("terminal.json"),
        build_operation_terminal(&terminal).unwrap(),
    )
    .unwrap();
    assert!(classify_recovery_terminal(&attempt, false).is_err());
    for (outcome, expected) in [
        (
            serde_json::json!({"kind":"not_started","stage":"spawn","error":"failed","provider_not_launched":true}),
            RecoveryTerminalFact::NotStarted,
        ),
        (
            serde_json::json!({"kind":"terminated","reason":"start_evidence_rejected","cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}}),
            RecoveryTerminalFact::RegressionTerminatedAndCleaned,
        ),
    ] {
        result["outcome"] = outcome;
        let bytes = build_operation_result(&result).unwrap();
        std::fs::write(attempt.join("result.json"), &bytes).unwrap();
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        std::fs::write(
            attempt.join("terminal.json"),
            build_operation_terminal(&terminal).unwrap(),
        )
        .unwrap();
        assert_eq!(
            classify_recovery_terminal(&attempt, false).unwrap(),
            expected
        );
    }
}
