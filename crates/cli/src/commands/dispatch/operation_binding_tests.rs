use super::*;
use test_engine::operation_record::{
    build_operation_claim, build_operation_result, build_operation_started,
    build_operation_terminal, inspect_recovery_records, operation_attempt_path,
    operation_create_file, operation_sha256, parse_operation_binding, parse_operation_started,
    parse_operation_terminal,
};

pub(in crate::commands) struct RecoveryFixture {
    pub(in crate::commands) dir: tempfile::TempDir,
    pub(in crate::commands) task: String,
    pub(in crate::commands) attempt: String,
    pub(in crate::commands) operation: PathBuf,
    pub(in crate::commands) evidence: String,
    owner_alive: bool,
    pub(in crate::commands) revision: u64,
}

impl RecoveryFixture {
    pub(in crate::commands) fn new() -> Self {
        Self::build(false).0
    }

    /// With `guarded` set, the fixture holds the coordinator state of a
    /// guarded test phase that claimed a driver envelope, plus the driver
    /// that still holds its terminal records. The regression records stay
    /// as the real run wrote them until the caller closes the driver.
    pub(in crate::commands) fn build(
        guarded: bool,
    ) -> (
        Self,
        Option<RegressionDriver>,
        pipeline::coordinator::CoordinatorState,
    ) {
        use pipeline::coordinator::{ContinuationProfile, CoordinatorState, ExecutionBinding};
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial",
            ][..],
        ] {
            assert!(std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let head = std::process::Command::new("git")
            .current_dir(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let head = String::from_utf8(head.stdout).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"recovery-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
        let task = format!("{}-{:02}", 'T', 1);
        let source = root.join(".dev/plans/fixture.prompt.md");
        let body = format!(
                "## Status\n\nTask Final Commit: {}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p recovery-fixture --lib`\n",
                head.trim()
            );
        std::fs::write(&source, &body).unwrap();
        let mut state = CoordinatorState::new_legacy(
            "fixture",
            &operation_sha256(body.as_bytes()),
            &task,
            "test",
        );
        state.profile = ContinuationProfile::CodexStopV1;
        state.activation_digest = Some("fixture-activation".into());
        state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
            version: 1,
            run_id: "run".into(),
            canonical_worktree: root.to_string_lossy().into(),
            plan_scope: "fixture".into(),
            host_session: None,
            host_window: None,
        });
        state.execution_binding = Some(ExecutionBinding {
            version: 1,
            binding_scope: "scope".into(),
            worktree_root: root.to_string_lossy().into(),
            executable_path: "exe".into(),
            executable_sha256: "hash".into(),
        });
        let binding = state.execution_binding.as_ref().unwrap().digest().unwrap();
        let mut driver = None;
        if guarded {
            state.retry.max_attempts = 3;
            state.claim_attempt("driver".into()).unwrap();
            state.bind_process(std::process::id(), None).unwrap();
            driver = Some(RegressionDriver::new(
                state.active_attempt.clone().unwrap(),
                state.revision,
            ));
        }
        run_task_regressions(
            &root,
            &source,
            &task,
            "run",
            &binding,
            driver.as_mut(),
            None,
        )
        .unwrap();
        let coordinator = root.join(".dev/pipeline/fixture/coordinator.json");
        std::fs::write(coordinator, serde_json::to_vec(&state).unwrap()).unwrap();
        let operations =
            root.join(resolve_receipt_path(Some(&source), Some(&task), "operations").unwrap());
        let key_dir = std::fs::read_dir(operations)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let operation = std::fs::read_dir(&key_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let attempt = operation.file_name().unwrap().to_str().unwrap().to_owned();
        let evidence = format!(".dev/pipeline/fixture/{task}/recovery/{attempt}.json");
        let mut fixture = Self {
            dir,
            task,
            attempt,
            operation,
            evidence,
            owner_alive: false,
            revision: state.revision,
        };
        if !guarded {
            fixture.set_outcome(serde_json::json!({"kind":"not_started","stage":"spawn","error":"failed","provider_not_launched":true}));
        }
        (fixture, driver, state)
    }

    pub(in crate::commands) fn not_started() -> serde_json::Value {
        serde_json::json!({"kind":"not_started","stage":"spawn","error":"failed","provider_not_launched":true})
    }

    pub(in crate::commands) fn set_outcome(&mut self, outcome: serde_json::Value) {
        let read = |name| std::fs::read(self.operation.join(name)).unwrap();
        let mut claim = parse_operation_claim(&read("claim.json")).unwrap();
        claim["owner"] = serde_json::json!({"pid":0,"process_birth":null});
        let claim_bytes = build_operation_claim(&claim).unwrap();
        std::fs::write(self.operation.join("claim.json"), &claim_bytes).unwrap();
        let mut result = parse_operation_result(&read("result.json")).unwrap();
        let mut terminal = parse_operation_terminal(&read("terminal.json")).unwrap();
        for record in [&mut result, &mut terminal] {
            record["claim_sha256"] = operation_sha256(&claim_bytes).into();
            record["started_sha256"] = serde_json::Value::Null;
        }
        result["outcome"] = outcome;
        let bytes = build_operation_result(&result).unwrap();
        std::fs::write(self.operation.join("result.json"), &bytes).unwrap();
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        std::fs::write(
            self.operation.join("terminal.json"),
            build_operation_terminal(&terminal).unwrap(),
        )
        .unwrap();
        let started = self.operation.join("started.json");
        if started.exists() {
            std::fs::remove_file(started).unwrap();
        }
        let key = claim["operation_key"].as_str().unwrap();
        let relative = format!(
            ".dev/pipeline/fixture/{}/operations/{key}/{}/claim.json",
            self.task, self.attempt
        );
        let investigation = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":self.attempt,"expected_revision":self.revision,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":relative,"sha256":operation_sha256(&claim_bytes)}]});
        let path = self.dir.path().join(&self.evidence);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, investigation.to_string()).unwrap();
    }

    pub(in crate::commands) fn verify(&self) -> String {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        if self.owner_alive {
            command.env("GAL_TEST_RECOVERY_OWNER_ALIVE", "1");
        }
        let output = command
            .args([
                "--exact",
                "commands::pipeline_driver::tests::recovery_verification_child",
                "--nocapture",
            ])
            .env("GAL_RECOVERY_FIXTURE_ROOT", self.dir.path())
            .env("GAL_RECOVERY_FIXTURE_EVIDENCE", &self.evidence)
            .env("GAL_RECOVERY_FIXTURE_ATTEMPT", &self.attempt)
            .env("GAL_RECOVERY_FIXTURE_TASK", &self.task)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }
}

/// The state a failed guarded test phase holds in memory before it closes:
/// the envelope is finished and the retry is recorded.
pub(in crate::commands) fn closing_state(
    state: &pipeline::coordinator::CoordinatorState,
) -> pipeline::coordinator::CoordinatorState {
    let mut closing = state.clone();
    closing
        .finish_attempt("driver", Some("test-dispatch:Error;verdict:fail".into()))
        .unwrap();
    closing.record_retry("test-verdict-failed".into());
    closing
}

pub(in crate::commands) fn read_terminal(fixture: &RecoveryFixture) -> serde_json::Value {
    parse_operation_terminal(&std::fs::read(fixture.operation.join("terminal.json")).unwrap())
        .unwrap()
}

#[test]
fn recovery_verifies_not_started_from_records() {
    let fixture = RecoveryFixture::new();
    let output = fixture.verify();
    assert!(output.contains("terminal: NotStarted"), "{output}");
    assert!(output.contains("recovery successor created"), "{output}");
}

/// A recovery accepts a not-started or a terminated attempt as its predecessor. Until its successor
/// claim is written, nothing else marks the operation as recovered, so an ordinary rerun beside
/// such an attempt must refuse by the outcome alone and start no attempt.
#[test]
fn ordinary_rerun_beside_a_recoverable_predecessor_without_a_successor_claim_is_refused() {
    let terminated = serde_json::json!({"kind":"terminated","reason":"Deadline",
        "cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}});
    for outcome in [RecoveryFixture::not_started(), terminated] {
        let mut fixture = RecoveryFixture::new();
        fixture.set_outcome(outcome.clone());
        let key = fixture.operation.parent().unwrap().to_path_buf();
        assert!(!key.join("lineages").exists(), "{outcome}");
        let claim =
            parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
                .unwrap();
        let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
        let rerun = run_task_regressions(
            &root,
            &root.join(".dev/plans/fixture.prompt.md"),
            &fixture.task,
            claim["binding"]["run_id"].as_str().unwrap(),
            claim["binding"]["execution_binding_sha256"]
                .as_str()
                .unwrap(),
            None,
            None,
        );
        assert!(rerun.is_err(), "{outcome}: {rerun:?}");
        assert_eq!(std::fs::read_dir(&key).unwrap().count(), 1, "{outcome}");
    }
}

#[test]
fn recovery_versioned_contract_refuses_before_successor_or_coordinator_write() {
    let fixture = RecoveryFixture::new();
    let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
    let source = root.join(".dev/plans/fixture.prompt.md");
    let body = std::fs::read_to_string(&source).unwrap();
    std::fs::write(
            &source,
            body.replace(
                "  - **Acceptance**:",
                "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n  - **Acceptance**:",
            ),
        )
        .unwrap();
    let coordinator = root.join(".dev/pipeline/fixture/coordinator.json");
    let before = std::fs::read(&coordinator).unwrap();
    let output = fixture.verify();
    assert!(
        output.contains("versioned recovery requires bounded successor binding"),
        "{output}"
    );
    assert!(!output.contains("recovery successor created"), "{output}");
    assert_eq!(std::fs::read(coordinator).unwrap(), before);
    assert!(!fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .exists());

    // A held custody marker proves rejection precedes both custody acquisition
    // and the observation that follows it in the public guarded wrapper.
    let custody = root.join(".dev/pipeline/fixture/.operation-custody");
    std::fs::create_dir(&custody).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "commands::pipeline_driver::tests::recovery_verification_child",
            "--nocapture",
        ])
        .env("GAL_TEST_RECOVERY_ENTRY", "1")
        .env("GAL_RECOVERY_FIXTURE_ROOT", &root)
        .env("GAL_RECOVERY_FIXTURE_EVIDENCE", &fixture.evidence)
        .env("GAL_RECOVERY_FIXTURE_ATTEMPT", &fixture.attempt)
        .env("GAL_RECOVERY_FIXTURE_TASK", &fixture.task)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("versioned recovery requires bounded successor binding"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(custody.is_dir());
    assert_eq!(
        std::fs::read(root.join(".dev/pipeline/fixture/coordinator.json")).unwrap(),
        before
    );
    assert!(!fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .exists());
}

#[test]
fn recovery_deadline_and_cancellation_do_not_expand_legacy_permission() {
    let mut fixture = RecoveryFixture::new();
    for reason in ["Deadline", "Cancelled", "Wait"] {
        fixture.set_outcome(serde_json::json!({"kind":"terminated","reason":reason,"cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}}));
        let error = classify_recovery_terminal(&fixture.operation, false).unwrap_err();
        assert!(error.contains("terminal outcome is not trusted"), "{error}");
    }
}

#[test]
fn recovery_runs_regression_without_changing_predecessor() {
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
    let output = fixture.verify();
    assert!(output.contains("outcome=Exited"), "{output}");
    for (name, bytes) in names.iter().zip(before) {
        assert_eq!(std::fs::read(fixture.operation.join(name)).unwrap(), bytes);
    }
    assert!(fixture
        .verify()
        .contains("recovery successor already exists"));
}

#[test]
fn recovery_stops_on_failed_regression() {
    let fixture = RecoveryFixture::new();
    std::fs::write(fixture.dir.path().join(".engine-stand-in-issue"), "failure").unwrap();
    let output = fixture.verify();
    assert!(output.contains("regression did not succeed"), "{output}");
}

#[test]
fn recovery_refuses_successor_attempt_before_original_record_checks() {
    let mut fixture = RecoveryFixture::new();
    assert!(fixture.verify().contains("recovery successor created"));
    let lineage = fixture.attempt.clone();
    let path = fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .join(&lineage)
        .join("successor.json");
    let successor: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let attempt = successor["successor_attempt_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let directory = fixture.operation.parent().unwrap().join(&attempt);
    let bytes = std::fs::read(directory.join("claim.json")).unwrap();
    let claim = parse_operation_claim(&bytes).unwrap();
    fixture.attempt = attempt;
    fixture.evidence = format!(
        ".dev/pipeline/fixture/{}/recovery/{}.json",
        fixture.task, fixture.attempt
    );
    let key = claim["operation_key"].as_str().unwrap();
    let relative = format!(
        ".dev/pipeline/fixture/{}/operations/{key}/{}/claim.json",
        fixture.task, fixture.attempt
    );
    let investigation = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":fixture.attempt,"expected_revision":1,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":relative,"sha256":operation_sha256(&bytes)}]});
    std::fs::write(
        fixture.dir.path().join(&fixture.evidence),
        investigation.to_string(),
    )
    .unwrap();
    let output = fixture.verify();
    assert!(
        output.contains("recovery successor already exists"),
        "{output}"
    );
    assert!(directory.join("result.json").exists());
}

#[test]
fn recovery_refused_transition_preserves_coordinator_bytes() {
    let fixture = RecoveryFixture::new();
    let path = fixture
        .dir
        .path()
        .join(".dev/pipeline/fixture/coordinator.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["activation_digest"] = serde_json::Value::Null;
    std::fs::write(&path, state.to_string()).unwrap();
    let before = std::fs::read(&path).unwrap();
    let output = fixture.verify();
    assert!(output.contains("recovery transition refused"), "{output}");
    assert_eq!(before, std::fs::read(&path).unwrap());
    assert!(!fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .exists());
}

#[test]
fn recovery_refuses_live_owner_without_publishing_successor() {
    let mut fixture = RecoveryFixture::new();
    fixture.owner_alive = true;
    let birth = "observed-birth";
    let mut claim =
        parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
            .unwrap();
    claim["owner"] = serde_json::json!({"pid":std::process::id(),"process_birth":birth});
    let bytes = build_operation_claim(&claim).unwrap();
    std::fs::write(fixture.operation.join("claim.json"), &bytes).unwrap();
    let mut result =
        parse_operation_result(&std::fs::read(fixture.operation.join("result.json")).unwrap())
            .unwrap();
    result["claim_sha256"] = operation_sha256(&bytes).into();
    let result_bytes = build_operation_result(&result).unwrap();
    std::fs::write(fixture.operation.join("result.json"), &result_bytes).unwrap();
    let mut terminal =
        parse_operation_terminal(&std::fs::read(fixture.operation.join("terminal.json")).unwrap())
            .unwrap();
    terminal["claim_sha256"] = operation_sha256(&bytes).into();
    terminal["result_sha256"] = operation_sha256(&result_bytes).into();
    std::fs::write(
        fixture.operation.join("terminal.json"),
        build_operation_terminal(&terminal).unwrap(),
    )
    .unwrap();
    let evidence = fixture.dir.path().join(&fixture.evidence);
    let mut investigation: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&evidence).unwrap()).unwrap();
    investigation["refs"][0]["sha256"] = operation_sha256(&bytes).into();
    std::fs::write(evidence, investigation.to_string()).unwrap();
    let state = fixture
        .dir
        .path()
        .join(".dev/pipeline/fixture/coordinator.json");
    let before = std::fs::read(&state).unwrap();
    let output = fixture.verify();
    assert!(output.contains("recovery owner is live"), "{output}");
    assert_eq!(before, std::fs::read(state).unwrap());
    assert!(!fixture
        .operation
        .parent()
        .unwrap()
        .join("lineages")
        .exists());
}

#[test]
fn recovery_verifies_terminated_and_cleaned_from_records() {
    let mut fixture = RecoveryFixture::new();
    fixture.set_outcome(serde_json::json!({"kind":"terminated","reason":"start_evidence_rejected","cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}}));
    let output = fixture.verify();
    assert!(
        output.contains("terminal: RegressionTerminatedAndCleaned"),
        "{output}"
    );
    assert!(output.contains("recovery successor created"), "{output}");
}

#[test]
fn recovery_verifies_observed_values_instead_of_investigation_claims() {
    let fixture = RecoveryFixture::new();
    let path = fixture.dir.path().join(&fixture.evidence);
    let mut investigation: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    investigation["expected_revision"] = 1.into();
    std::fs::write(&path, investigation.to_string()).unwrap();
    let output = fixture.verify();
    assert!(
        output.contains("recovery observed binding mismatch"),
        "{output}"
    );
    assert!(!output.contains("verified recovery facts"), "{output}");
    let coordinator = fixture
        .dir
        .path()
        .join(".dev/pipeline/fixture/coordinator.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&coordinator).unwrap()).unwrap();
    state["revision"] = 1.into();
    std::fs::write(coordinator, state.to_string()).unwrap();
    let output = fixture.verify();
    assert!(output.contains("expected_revision: 1"), "{output}");
    assert!(output.contains("terminal: NotStarted"), "{output}");
    assert!(output.contains("recovery successor created"), "{output}");
}

#[test]
fn recovery_regression_driver_records_match_envelope() {
    use pipeline::coordinator::{ActiveAttempt, OperationRecoveryRequest, RecoveryOperationKind};
    for guarded in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"record-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
        let source = root.join(".dev/plans/fixture.prompt.md");
        let task = format!("{}-{:02}", 'T', 1);
        std::fs::write(&source, format!("## Status\n\nTask Final Commit: {}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p record-fixture --lib`\n", "a".repeat(40))).unwrap();
        let envelope = ActiveAttempt {
            attempt_id: "driver".into(),
            task_id: task.clone(),
            phase: "test".into(),
            process_id: Some(std::process::id()),
            process_birth: None,
            dispatch_claimed: true,
            route_binding: None,
        };
        let mut driver = guarded.then(|| RegressionDriver::new(envelope.clone(), 7));
        run_task_regressions(
            root,
            &source,
            &task,
            "run",
            "binding",
            driver.as_mut(),
            None,
        )
        .unwrap();
        if let Some(driver) = driver {
            driver.close(8).unwrap();
        }
        let operations =
            root.join(resolve_receipt_path(Some(&source), Some(&task), "operations").unwrap());
        let key = std::fs::read_dir(operations)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let attempt = std::fs::read_dir(key)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let claim =
            parse_operation_claim(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
        let terminal =
            parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap())
                .unwrap();
        assert_eq!(
            claim["driver_attempt"],
            serde_json::json!(guarded.then_some(&envelope))
        );
        assert_eq!(
            claim["coordinator_revision"],
            serde_json::json!(guarded.then_some(7))
        );
        assert_eq!(
            terminal["driver_closure"],
            if guarded {
                serde_json::json!({"driver_attempt":envelope,"closed_revision":8,"provider_not_launched":true})
            } else {
                serde_json::Value::Null
            }
        );
        let binding = &claim["binding"];
        let request = OperationRecoveryRequest {
            expected_revision: 8,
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
        assert!(verify_recovery_binding(&attempt, &request, &guarded.then_some(envelope)).is_ok());
    }
}

#[test]
fn recovery_records_refuse_missing_and_malformed_claim() {
    let directory = tempfile::tempdir().unwrap();
    assert!(inspect_recovery_records(directory.path())
        .unwrap_err()
        .contains("claim.json unavailable"));
    std::fs::write(directory.path().join("claim.json"), b"{}").unwrap();
    assert!(inspect_recovery_records(directory.path())
        .unwrap_err()
        .contains("invalid claim"));
}

fn binding() -> serde_json::Value {
    serde_json::json!({"schema_version": 1, "canonical_worktree": "/work", "canonical_prompt_path": "/work/plan", "plan_scope": "plan", "run_id": "run", "task_id": "task", "phase": "test", "commit": "commit", "prompt_sha256": "prompt", "execution_binding_sha256": "execution", "baseline_sha256": "baseline", "authority": {"kind": "regression", "argv": ["test"], "acceptance_sha256": "acceptance"}})
}

#[test]
fn operation_records_are_closed() {
    let common = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding(),"operation_key":"key","attempt_id":"attempt","original_lineage_id":"lineage","predecessor_attempt_id":null});
    let cases: &[(
        &str,
        serde_json::Value,
        fn(&serde_json::Value) -> Result<Vec<u8>, String>,
        fn(&[u8]) -> Result<serde_json::Value, String>,
    )] = &[
        (
            "claim",
            serde_json::json!({"owner":{"pid":1,"process_birth":null},"driver_attempt":null,"coordinator_revision":null}),
            build_operation_claim,
            parse_operation_claim,
        ),
        (
            "started",
            serde_json::json!({"claim_sha256":"hash","process":{"pid":1,"process_birth":null}}),
            build_operation_started,
            parse_operation_started,
        ),
        (
            "result",
            serde_json::json!({"claim_sha256":"hash","started_sha256":null,"outcome":{"kind":"exited","code":0},"duration_ms":1,"stdout":{"path":"stdout.out","sha256":"hash"},"stderr":{"path":"stderr.out","sha256":"hash"}}),
            build_operation_result,
            parse_operation_result,
        ),
        (
            "terminal",
            serde_json::json!({"claim_sha256":"hash","started_sha256":null,"result_sha256":"hash","driver_closure":null}),
            build_operation_terminal,
            parse_operation_terminal,
        ),
    ];
    for (kind, extra, build, parse) in cases {
        let mut value = common.clone();
        value["record_kind"] = (*kind).into();
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let bytes = build(&value).unwrap();
        assert_eq!(parse(&bytes).unwrap(), value);
        let duplicate =
            String::from_utf8(bytes)
                .unwrap()
                .replacen('{', "{\"schema_version\":1,", 1);
        assert!(parse(duplicate.as_bytes()).is_err());
        value["schema_version"] = 2.into();
        assert!(parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
}

#[test]
fn operation_path_and_exclusive_files() {
    let source = Path::new(".dev/plans/fix-one.prompt.md");
    let task = format!("{}-{:02}", 'T', 1);
    let path = operation_attempt_path(source, &task, "key", "attempt").unwrap();
    assert_eq!(
        path,
        PathBuf::from(format!(
            ".dev/pipeline/fix-one/{task}/operations/key/attempt"
        ))
    );
    assert!(operation_attempt_path(source, &task, "../key", "attempt").is_err());
    assert!(operation_attempt_path(source, &task, "key", "..\\attempt").is_err());
    let temp = std::env::temp_dir().join(format!(
        "gal-operation-{}-{}",
        std::process::id(),
        gal_foundation::time::now_timestamp().replace(':', "-")
    ));
    for name in [
        "claim.json",
        "started.json",
        "result.json",
        "terminal.json",
        "stdout.out",
        "stderr.out",
    ] {
        drop(operation_create_file(&temp, name).unwrap());
        assert!(operation_create_file(&temp, name).is_err());
    }
    std::fs::remove_dir_all(temp).unwrap();
}

#[test]
fn operation_binding_key_and_closed_fields() {
    let value = binding();
    let key = operation_key(&value).unwrap();
    assert_eq!(key, operation_key(&value).unwrap());
    for field in ["run_id", "task_id", "commit"] {
        let mut changed = value.clone();
        changed[field] = "changed".into();
        assert_ne!(key, operation_key(&changed).unwrap());
    }
    let mut changed = value.clone();
    changed["authority"]["argv"] = serde_json::json!(["test", "--bins"]);
    assert_ne!(key, operation_key(&changed).unwrap());
    changed = value.clone();
    changed["extra"] = true.into();
    assert!(operation_key(&changed).is_err());
    changed = value.clone();
    changed.as_object_mut().unwrap().remove("run_id");
    assert!(operation_key(&changed).is_err());
    changed = value.clone();
    changed["schema_version"] = 2.into();
    assert!(operation_key(&changed).is_err());
    let text = serde_json::to_string(&value).unwrap();
    let duplicate = text.replacen("{", "{\"run_id\":\"duplicate\",", 1);
    assert!(parse_operation_binding(duplicate.as_bytes()).is_err());
}
