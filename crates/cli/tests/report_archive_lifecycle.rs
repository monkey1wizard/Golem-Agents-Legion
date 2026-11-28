use pipeline::{
    report::{EvidenceRecord, EvidenceStore},
    usage::digest_bytes,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture {
    repo: tempfile::TempDir,
    external: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let repo = tempfile::tempdir().unwrap();
        let output = Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        fs::create_dir_all(repo.path().join(".dev/plans")).unwrap();
        fs::create_dir_all(repo.path().join(".dev/pipeline/archive")).unwrap();
        for name in ["archive.md", "archive.prompt.md"] {
            fs::write(
                repo.path().join(".dev/plans").join(name),
                "# Archive\nrequirements and criteria\n",
            )
            .unwrap();
        }
        fs::write(repo.path().join(".dev/mistake-register.md"), "# Mistakes\n").unwrap();
        fs::write(
            repo.path()
                .join(".dev/pipeline/archive/preflight.receipt.md"),
            "run_id: archive-run\n",
        )
        .unwrap();
        Self {
            repo,
            external: tempfile::tempdir().unwrap(),
        }
    }

    fn call(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_gal"))
            .args(args)
            .current_dir(self.repo.path())
            .output()
            .unwrap()
    }

    fn archive(&self, boundary: &str) -> Output {
        self.call(&[
            "finalize-check",
            ".dev/plans/archive.prompt.md",
            "--archive",
            "--run",
            "archive-run",
            "--source-worktree",
            self.repo.path().to_str().unwrap(),
            "--boundary",
            boundary,
        ])
    }

    fn verify(&self, proof: &str, set: &str, run: &str, boundary: &str) -> Output {
        self.call(&[
            "finalize-check",
            "--verify-archive",
            "--archive-proof",
            proof,
            "--source-set",
            set,
            "--run",
            run,
            "--source-worktree",
            self.repo.path().to_str().unwrap(),
            "--boundary",
            boundary,
        ])
    }

    fn proof_path(&self, id: &str) -> PathBuf {
        self.repo
            .path()
            .join(".git/gal/archive/v1/proofs")
            .join(format!("{id}.json"))
    }

    fn proof(&self, id: &str) -> Value {
        serde_json::from_slice(&fs::read(self.proof_path(id)).unwrap()).unwrap()
    }

    fn publish(&self, id: &str, content: Value) {
        EvidenceStore::open(&self.repo.path().join(".git"))
            .unwrap()
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: id.into(),
                operation_id: "op-0123456789abcdef".into(),
                run_id: "archive-run".into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "test".into(),
                source_kind: "source-registration".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    }

    fn remove_plans(&self) {
        for name in ["archive.md", "archive.prompt.md"] {
            fs::remove_file(self.repo.path().join(".dev/plans").join(name)).unwrap();
        }
    }

    fn main_proof(&self) -> String {
        let output = self.archive("pipeline-clean");
        let id = field(&output, "archive_proof_id");
        field(
            &self.verify(
                &id,
                &field(&output, "source_set_id"),
                "archive-run",
                "pipeline-clean",
            ),
            "terminal_operation_id",
        );
        id
    }

    fn clean(&self, id: &str) -> Output {
        self.call(&[
            "pipeline-clean",
            ".dev/plans/archive.prompt.md",
            "--run",
            "archive-run",
            "--archive-proof",
            id,
        ])
    }

    fn terminal(&self, output: &Output, status: &str) -> Value {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let operation = stdout
            .lines()
            .find_map(|line| line.strip_prefix("terminal_operation_id: "))
            .unwrap();
        let value: Value = serde_json::from_slice(
            &fs::read(
                self.repo
                    .path()
                    .join(".git/gal/archive/v1/operations")
                    .join(format!("{operation}.json")),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(value["operation_id"], operation);
        assert_eq!(value["terminal_operation_id"], operation);
        assert_eq!(value["source_kind"], "operation-end");
        assert_eq!(value["status"], status);
        value
    }
}

fn field(output: &Output, key: &str) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}: ")))
        .unwrap()
        .to_owned()
}

fn refused(output: Output) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("refused"));
}

#[test]
fn cleanup_without_proof_refuses_bound_run_and_preserves_scope() {
    let fixture = Fixture::new();
    for name in ["archive.md", "archive.prompt.md"] {
        fs::remove_file(fixture.repo.path().join(".dev/plans").join(name)).unwrap();
    }
    refused(fixture.call(&["pipeline-clean", ".dev/plans/archive.prompt.md"]));
    assert!(fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/preflight.receipt.md")
        .exists());
}

#[test]
fn cleanup_without_bound_run_reports_archive_absence() {
    let fixture = Fixture::new();
    for name in ["archive.md", "archive.prompt.md"] {
        fs::remove_file(fixture.repo.path().join(".dev/plans").join(name)).unwrap();
    }
    fs::remove_file(
        fixture
            .repo
            .path()
            .join(".dev/pipeline/archive/preflight.receipt.md"),
    )
    .unwrap();
    let output = fixture.call(&["pipeline-clean", ".dev/plans/archive.prompt.md"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("archive: none (no-bound-run)"));
    assert!(!fixture.repo.path().join(".dev/pipeline/archive").exists());
}

#[test]
fn archive_verifies_without_report_and_retains_closeout_identity() {
    for boundary in ["worktree-remove", "pipeline-clean"] {
        let fixture = Fixture::new();
        let external = fixture.external.path().join("diagnostic.txt");
        fs::write(&external, "failure diagnostic\n").unwrap();
        fixture.publish("external-output", json!({"output_path":external}));
        let output = fixture.archive(boundary);
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        let proof = fixture.proof(&id);
        assert_eq!(proof["source_set_id"], set);
        assert!(proof["archive_set"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["content"] == "failure diagnostic\n"));
        assert!(!proof["to_delete_set"]
            .as_array()
            .unwrap()
            .contains(&json!(external)));
        let verified = fixture.verify(&id, &set, "archive-run", boundary);
        assert_eq!(
            field(&verified, "terminal_operation_id"),
            proof["terminal_operation_id"].as_str().unwrap()
        );
        assert!(fixture
            .repo
            .path()
            .join(".git/gal/archive/v1/closeout")
            .join(format!("{id}.json"))
            .is_file());
        assert!(fixture
            .repo
            .path()
            .join(".git/gal/archive/v1/verified")
            .join(format!("{id}.json"))
            .is_file());
        assert!(!fixture
            .repo
            .path()
            .join(".dev/pipeline/archive/finalize-check.receipt.md")
            .exists());
        assert!(!fixture
            .repo
            .path()
            .join(".dev/pipeline/archive/finalize-check.hygiene.receipt.md")
            .exists());
        assert!(fixture.repo.path().exists());
    }
}

#[test]
fn archive_rejects_parent_components_in_source_worktree() {
    let fixture = Fixture::new();
    let worktree = format!("{}/.dev/..", fixture.repo.path().display());
    let output = fixture.call(&[
        "finalize-check",
        ".dev/plans/archive.prompt.md",
        "--archive",
        "--run",
        "archive-run",
        "--source-worktree",
        &worktree,
        "--boundary",
        "worktree-remove",
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("archive source contains parent traversal"));
    assert!(fixture
        .repo
        .path()
        .join(".dev/plans/archive.prompt.md")
        .is_file());
    assert!(!fixture
        .repo
        .path()
        .join(".git/gal/archive/v1/proofs")
        .exists());
}

#[test]
fn verification_refuses_wrong_identity_changed_sources_and_corrupt_archive() {
    for change in [
        "run", "set", "boundary", "digest", "added", "deleted", "corrupt", "reopened",
    ] {
        let fixture = Fixture::new();
        let output = fixture.archive("worktree-remove");
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        match change {
            "digest" => fs::write(
                fixture.repo.path().join(".dev/mistake-register.md"),
                "changed",
            )
            .unwrap(),
            "added" => fs::write(
                fixture
                    .repo
                    .path()
                    .join(".dev/pipeline/archive/new-output.txt"),
                "new",
            )
            .unwrap(),
            "deleted" => {
                fs::remove_file(fixture.repo.path().join(".dev/plans/archive.md")).unwrap()
            }
            "corrupt" => fs::write(fixture.proof_path(&id), "{}").unwrap(),
            "reopened" => {
                fs::remove_file(
                    fixture
                        .repo
                        .path()
                        .join(".git/gal/usage/v1/archive-run/.closed"),
                )
                .unwrap();
            }
            _ => {}
        }
        refused(fixture.verify(
            &id,
            if change == "set" { "wrong" } else { &set },
            if change == "run" {
                "wrong-run"
            } else {
                "archive-run"
            },
            if change == "boundary" {
                "pipeline-clean"
            } else {
                "worktree-remove"
            },
        ));
        assert!(fixture.repo.path().exists());
    }
}

#[test]
fn verification_refuses_another_worktree() {
    let fixture = Fixture::new();
    let output = fixture.archive("worktree-remove");
    let id = field(&output, "archive_proof_id");
    let set = field(&output, "source_set_id");
    let other = Fixture::new();
    fs::create_dir_all(other.repo.path().join(".git/gal/archive/v1/proofs")).unwrap();
    fs::copy(fixture.proof_path(&id), other.proof_path(&id)).unwrap();
    refused(other.verify(&id, &set, "archive-run", "worktree-remove"));
    assert!(fixture.repo.path().exists());
}

#[test]
fn active_writer_uncovered_source_and_archive_write_failure_refuse() {
    for change in ["active", "missing", "digest", "write-failure"] {
        let fixture = Fixture::new();
        match change {
            "active" => {
                fs::write(fixture.repo.path().join(".dev/pipeline/archive/coordinator.json"), r#"{"accounting_run":{"run_id":"archive-run"},"active_attempt":{"attempt_id":"busy"}}"#).unwrap();
            }
            "missing" => fixture.publish(
                "missing",
                json!({"output_path":fixture.external.path().join("missing.txt")}),
            ),
            "digest" => {
                let path = fixture.external.path().join("spec.md");
                fs::write(&path, "changed").unwrap();
                fixture.publish(
                    "mismatch",
                    json!({"spec_path":path,"spec_sha256":digest_bytes(b"original")}),
                );
            }
            "write-failure" => {
                fs::create_dir_all(fixture.repo.path().join(".git/gal/archive/v1")).unwrap();
                fs::write(
                    fixture.repo.path().join(".git/gal/archive/v1/proofs"),
                    "blocked",
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        refused(fixture.archive("worktree-remove"));
        assert!(fixture
            .repo
            .path()
            .join(".dev/plans/archive.prompt.md")
            .is_file());
    }
}

fn host_archive_attempt(
    fixture: &Fixture,
    attempt: &str,
    terminal: &str,
) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    use dispatch::host_attempt_state::HostAttemptState;

    let root = fixture.repo.path().canonicalize().unwrap();
    let task = root.join(".dev/pipeline/archive/task-a");
    let attempts = task.join("host-attempts");
    fs::create_dir_all(&attempts).unwrap();
    let snapshot = task.join("task-a-test.prompt.bak");
    let spec = attempts.join(format!("{attempt}.spec.md"));
    let log = attempts.join(format!("{attempt}.log.md"));
    let receipt = task.join("task-a-test.receipt.md");
    let manifest = attempts.join(format!("{attempt}.json"));
    let state: HostAttemptState = serde_json::from_value(json!({
        "attempt_id": attempt,
        "worktree": root,
        "prompt": root.join(".dev/plans/archive.prompt.md"),
        "task": "task-a",
        "phase": "test",
        "profile": "legacy_interactive",
        "run_id": "archive-run",
        "host": "codex",
        "mode": "host-subagent",
        "spec_path": spec,
        "spec_sha256": digest_bytes(b"spec"),
        "receipt_path": receipt,
        "log_path": log,
        "snapshot_path": snapshot,
        "snapshot_sha256": digest_bytes(attempt.as_bytes()),
        "started_at": "2026-11-13T10:00:00.000Z",
        "model": "test-model",
    }))
    .unwrap();
    fs::write(&manifest, state.encode_immutable().unwrap()).unwrap();
    fs::write(
        &log,
        format!(
            "GAL-DISPATCH-LOG v1\ntimestamp_start: {}\nattempt_id: {attempt}\nexecutor: host-subagent\nhost: codex\nphase: test\ntask_id: task-a\nterminal_state: {terminal}\n---STDOUT---\n\n---STDERR---\n",
            state.started_at
        ),
    )
    .unwrap();
    fs::write(&receipt, "task receipt").unwrap();
    (manifest, log, snapshot, spec, receipt)
}

#[test]
fn main_archive_excludes_unbound_gate_evidence_for_another_plan() {
    let fixture = Fixture::new();
    let root = fixture.repo.path();
    let store = EvidenceStore::open(&root.join(".git")).unwrap();
    let operation = "op-1234567890abcdef";
    let entry = "entry-1234567890abcdef";
    for (event_id, kind, content) in [
        (
            operation,
            "operation-begin",
            json!({"run_id":null,"worktree":root}),
        ),
        (
            "foreign-expectation",
            "verification-expected",
            json!({"receipt_path":".dev/pipeline/closed-plan/finalize-check.hygiene.receipt.md"}),
        ),
        (
            "foreign-end",
            "operation-end",
            json!({"status":"completed"}),
        ),
    ] {
        store
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: event_id.into(),
                operation_id: operation.into(),
                run_id: entry.into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "receipt-verification".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    }
    let output = fixture.archive("pipeline-clean");
    let id = field(&output, "archive_proof_id");
    let set = field(&output, "source_set_id");
    field(
        &fixture.verify(&id, &set, "archive-run", "pipeline-clean"),
        "terminal_operation_id",
    );
    assert!(!fixture.proof(&id).to_string().contains(entry));
    assert!(store.read(entry, "foreign-expectation").is_ok());
}
#[test]
fn archive_verifies_cleaned_host_attempts_with_shared_snapshot_path() {
    let fixture = Fixture::new();
    let completed = host_archive_attempt(&fixture, "host_1_1", "completed");
    let abandoned = host_archive_attempt(&fixture, "host_1_2", "abandoned");
    let output = fixture.archive("worktree-remove");
    let id = field(&output, "archive_proof_id");
    let set = field(&output, "source_set_id");
    field(
        &fixture.verify(&id, &set, "archive-run", "worktree-remove"),
        "terminal_operation_id",
    );
    let proof = fixture.proof(&id);
    let sources = proof["archive_set"].as_array().unwrap();
    for path in [
        &completed.0,
        &completed.1,
        &abandoned.0,
        &abandoned.1,
        &completed.4,
    ] {
        assert!(sources
            .iter()
            .any(|entry| entry["path"] == json!(path) && entry["original_sha256"].is_string()));
    }
    for path in [&completed.2, &completed.3, &abandoned.3] {
        assert!(sources
            .iter()
            .any(|entry| entry["path"] == json!(path) && entry["original_sha256"].is_null()));
        assert!(!path.exists());
    }
}

#[test]
fn finalize_review_host_attempt_lifecycle() {
    use dispatch::host_attempt_state::HostAttemptState;

    // The designated receipt is absent after an abandoned review, unless a later retry writes it.
    for case in ["abandoned", "retried", "completed-without-receipt"] {
        let fixture = Fixture::new();
        // Two terminated attempts of one task and phase share the snapshot that the second wrote.
        let first = host_archive_attempt(&fixture, "host_1_1", "abandoned");
        let second = host_archive_attempt(&fixture, "host_1_2", "completed");
        for attempt in [&first, &second] {
            fs::write(&attempt.3, "spec").unwrap();
        }
        fs::write(&second.2, "host_1_2").unwrap();
        let root = fixture.repo.path().canonicalize().unwrap();
        let task = root.join(".dev/pipeline/archive/finalize-review");
        let attempts = task.join("host-attempts");
        fs::create_dir_all(&attempts).unwrap();
        let receipt = task.join("finalize-review.receipt.md");
        let snapshot = task.join("finalize-review-finalize-review.prompt.bak");
        let review = |attempt: &str, terminal: &str| {
            let manifest = attempts.join(format!("{attempt}.json"));
            let spec = attempts.join(format!("{attempt}.spec.md"));
            let log = attempts.join(format!("{attempt}.log.md"));
            let mut state = HostAttemptState::load(&first.0, "host_1_1").unwrap();
            state.attempt_id = attempt.into();
            state.task = "finalize-review".into();
            state.phase = "finalize-review".into();
            state.spec_path = spec.clone();
            state.log_path = log.clone();
            state.snapshot_path = snapshot.clone();
            state.snapshot_sha256 = Some(digest_bytes(attempt.as_bytes()));
            state.receipt_path = Some(receipt.clone());
            fs::write(&manifest, state.encode_immutable().unwrap()).unwrap();
            fs::write(&spec, "spec").unwrap();
            fs::write(&snapshot, attempt).unwrap();
            fs::write(
                &log,
                format!(
                    "GAL-DISPATCH-LOG v1\ntimestamp_start: {}\nattempt_id: {attempt}\nexecutor: host-subagent\nhost: codex\nphase: finalize-review\ntask_id: finalize-review\nterminal_state: {terminal}\n---STDOUT---\n\n---STDERR---\n",
                    state.started_at
                ),
            )
            .unwrap();
            [manifest, spec, log]
        };
        let terminal = if case == "completed-without-receipt" {
            "completed"
        } else {
            "abandoned"
        };
        let mut reviews = review("host_2_1", terminal).to_vec();
        if case == "retried" {
            reviews.extend(review("host_2_2", "completed"));
            fs::write(&receipt, "review receipt").unwrap();
        }

        let output = fixture.archive("worktree-remove");
        if case == "completed-without-receipt" {
            assert!(String::from_utf8_lossy(&output.stderr).contains("uncovered registered source"));
            refused(output);
            continue;
        }
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        field(
            &fixture.verify(&id, &set, "archive-run", "worktree-remove"),
            "terminal_operation_id",
        );

        let proof = fixture.proof(&id);
        let sources = proof["archive_set"].as_array().unwrap();
        let items = |path: &PathBuf| -> Vec<&Value> {
            sources
                .iter()
                .filter(|entry| entry["path"] == json!(path))
                .collect()
        };
        for path in reviews.iter().chain([
            &snapshot, &first.0, &first.1, &first.3, &second.0, &second.1, &second.3,
        ]) {
            assert_eq!(items(path).len(), 1, "{case}: {path:?}");
        }
        assert_eq!(
            items(&receipt).len(),
            usize::from(case == "retried"),
            "{case}"
        );
        let shared = items(&second.2);
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0]["class"], "live");
        assert_eq!(shared[0]["original_sha256"], digest_bytes(b"host_1_2"));
        assert!(items(&first.0)[0]["content"]
            .as_str()
            .unwrap()
            .contains(&digest_bytes(b"host_1_1")));
    }
}
#[test]
fn archive_refuses_unproven_host_cleanup_and_still_checks_other_sources() {
    use dispatch::host_attempt_state::HostAttemptState;

    for case in [
        "started",
        "duplicate-status",
        "unbound-log",
        "missing-log",
        "claim",
        "wrong-run",
        "wrong-path",
        "bad-manifest",
        "missing-receipt",
        "present-corrupt-spec",
        "registered-missing-spec",
    ] {
        let fixture = Fixture::new();
        let (manifest, log, snapshot, spec, receipt) = host_archive_attempt(
            &fixture,
            "host_1_1",
            if case == "started" {
                "started"
            } else {
                "completed"
            },
        );
        match case {
            "started" => {}
            "duplicate-status" | "unbound-log" => {
                let contents = fs::read_to_string(&log).unwrap();
                let replacement = if case == "duplicate-status" {
                    contents.replace(
                        "terminal_state: completed",
                        "terminal_state: completed\nterminal_state: started",
                    )
                } else {
                    contents.replace("attempt_id: host_1_1", "attempt_id: host_1_2")
                };
                fs::write(log, replacement).unwrap();
            }
            "missing-log" => fs::remove_file(log).unwrap(),
            "claim" => fs::create_dir(manifest.with_extension("close-claim")).unwrap(),
            "wrong-run" | "wrong-path" => {
                let mut state = HostAttemptState::load(&manifest, "host_1_1").unwrap();
                if case == "wrong-run" {
                    state.run_id = "other-run".into();
                } else {
                    state.snapshot_path = snapshot.with_file_name("other.prompt.bak");
                }
                fs::write(manifest, state.encode_immutable().unwrap()).unwrap();
            }
            "bad-manifest" => {
                let mut envelope: Value =
                    serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
                envelope["sha256"] = json!(digest_bytes(b"wrong"));
                fs::write(manifest, serde_json::to_vec(&envelope).unwrap()).unwrap();
            }
            "missing-receipt" => fs::remove_file(receipt).unwrap(),
            "present-corrupt-spec" => fs::write(spec, "changed spec").unwrap(),
            "registered-missing-spec" => fixture.publish("missing-spec", json!({"spec_path":spec})),
            _ => unreachable!(),
        }
        let result = fixture.archive("worktree-remove");
        assert!(!result.status.success(), "case {case} should refuse");
    }
}

#[test]
fn archived_sources_redact_credentials_headers_and_known_values() {
    let fixture = Fixture::new();
    let raw = "OPENAI_API_KEY=sk-private-credential\nAuthorization: Bearer short-header-value\npassword=private-password\nknown plain-secret-value elsewhere\n";
    fs::write(
        fixture
            .repo
            .path()
            .join(".dev/pipeline/archive/task-spec.md"),
        raw,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gal"))
        .args([
            "finalize-check",
            ".dev/plans/archive.prompt.md",
            "--archive",
            "--run",
            "archive-run",
            "--source-worktree",
            fixture.repo.path().to_str().unwrap(),
            "--boundary",
            "worktree-remove",
        ])
        .env("GAL_ARCHIVE_KNOWN_SECRET", "plain-secret-value")
        .current_dir(fixture.repo.path())
        .output()
        .unwrap();
    let id = field(&output, "archive_proof_id");
    let proof_text = fs::read_to_string(fixture.proof_path(&id)).unwrap();
    for secret in [
        "sk-private-credential",
        "short-header-value",
        "private-password",
        "plain-secret-value",
    ] {
        assert!(!proof_text.contains(secret));
    }
    let proof = fixture.proof(&id);
    assert_eq!(proof["redaction_rule_version"], "archive-redaction-v1");
    let source = proof["archive_set"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["path"].as_str().unwrap().ends_with("task-spec.md"))
        .unwrap();
    assert_eq!(source["original_sha256"], digest_bytes(raw.as_bytes()));
    assert_eq!(source["original_length"], raw.len());
    assert!(source["content"].as_str().unwrap().contains("<redacted>"));
    assert!(fixture
        .verify(
            &id,
            &field(&output, "source_set_id"),
            "archive-run",
            "worktree-remove"
        )
        .status
        .success());
}

#[test]
fn closed_sources_refuse_usage_operations_and_evidence_publication() {
    let fixture = Fixture::new();
    let output = fixture.archive("worktree-remove");
    field(&output, "archive_proof_id");
    let result = fixture.call(&[
        "usage",
        "begin",
        "--phase",
        "planning",
        "--invocation",
        "closed",
        "--worktree",
        fixture.repo.path().to_str().unwrap(),
        "--host",
        "unknown",
    ]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Closed"));
    let result = fixture.call(&["finalize-check", ".dev/plans/archive.prompt.md"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Closed"));
    assert!(!fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/finalize-check.receipt.md")
        .exists());
    let record = EvidenceRecord {
        schema_version: 1,
        event_id: "late".into(),
        operation_id: "op-0123456789abcdef".into(),
        run_id: "archive-run".into(),
        plan_generation: None,
        task_id: None,
        attempt_id: None,
        parent_attempt_id: None,
        phase: "test".into(),
        source_kind: "test".into(),
        source_version: "1".into(),
        recorded_at_unix_ms: 1,
        content_hash: digest_bytes(b"null"),
        content: Value::Null,
    };
    assert!(matches!(
        EvidenceStore::open(&fixture.repo.path().join(".git"))
            .unwrap()
            .publish(&record),
        Err(pipeline::usage::StoreError::Closed(_))
    ));
    assert!(fixture
        .verify(
            &field(&output, "archive_proof_id"),
            &field(&output, "source_set_id"),
            "archive-run",
            "worktree-remove"
        )
        .status
        .success());
}

#[test]
fn rearchiving_replaces_the_closure_generation_and_revokes_old_proofs() {
    let fixture = Fixture::new();
    let first = fixture.archive("worktree-remove");
    let first_id = field(&first, "archive_proof_id");
    let first_set = field(&first, "source_set_id");
    assert!(fixture
        .verify(&first_id, &first_set, "archive-run", "worktree-remove")
        .status
        .success());
    fs::remove_file(
        fixture
            .repo
            .path()
            .join(".git/gal/usage/v1/archive-run/.closed"),
    )
    .unwrap();
    refused(fixture.verify(&first_id, &first_set, "archive-run", "worktree-remove"));
    let second = fixture.archive("worktree-remove");
    let second_id = field(&second, "archive_proof_id");
    assert_ne!(first_id, second_id);
    refused(fixture.verify(&first_id, &first_set, "archive-run", "worktree-remove"));
    assert!(fixture
        .verify(
            &second_id,
            &field(&second, "source_set_id"),
            "archive-run",
            "worktree-remove"
        )
        .status
        .success());
}

#[test]
fn active_store_lock_and_prompt_lease_refuse_archiving() {
    use fs2::FileExt;
    let fixture = Fixture::new();
    let directory = fixture.repo.path().join(".git/gal/usage/v1/archive-run");
    fs::create_dir_all(&directory).unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join(".lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    refused(fixture.archive("worktree-remove"));
    drop(lock);
    let operation = fixture
        .repo
        .path()
        .join(".git/gal/evidence/v1/.operation-lock");
    fs::create_dir_all(operation.parent().unwrap()).unwrap();
    let operation_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(operation)
        .unwrap();
    operation_lock.lock_exclusive().unwrap();
    refused(fixture.archive("worktree-remove"));
    drop(operation_lock);
    let directory = fixture
        .repo
        .path()
        .join(".dev/pipeline/.locks/prompt-writers");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("writer.lock"),
        format!(
            "owner_token=writer\nprompt={}\n",
            fixture
                .repo
                .path()
                .join(".dev/plans/archive.prompt.md")
                .display()
        ),
    )
    .unwrap();
    refused(fixture.archive("worktree-remove"));
}

#[test]
fn verification_refuses_writers_that_appear_after_archiving() {
    use fs2::FileExt;

    for writer in ["usage", "evidence", "operation", "coordinator", "prompt"] {
        let fixture = Fixture::new();
        let output = fixture.archive("worktree-remove");
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        let lock_path = match writer {
            "usage" => Some(".git/gal/usage/v1/archive-run/.lock"),
            "evidence" => Some(".git/gal/evidence/v1/archive-run/.lock"),
            "operation" => Some(".git/gal/evidence/v1/.operation-lock"),
            _ => None,
        };
        let _writer_lock = lock_path.map(|path| {
            let file = fs::OpenOptions::new()
                .write(true)
                .open(fixture.repo.path().join(path))
                .unwrap();
            file.lock_exclusive().unwrap();
            file
        });
        match writer {
            "coordinator" => {
                fs::write(
                    fixture.repo.path().join(".dev/pipeline/archive/coordinator.json"),
                    r#"{"accounting_run":{"run_id":"archive-run"},"active_attempt":{"attempt_id":"busy"}}"#,
                )
                .unwrap();
            }
            "prompt" => {
                let directory = fixture
                    .repo
                    .path()
                    .join(".dev/pipeline/.locks/prompt-writers");
                fs::create_dir_all(&directory).unwrap();
                fs::write(
                    directory.join("writer.lock"),
                    format!(
                        "owner_token=writer\nprompt={}\n",
                        fixture
                            .repo
                            .path()
                            .join(".dev/plans/archive.prompt.md")
                            .display()
                    ),
                )
                .unwrap();
            }
            _ => {}
        }
        refused(fixture.verify(&id, &set, "archive-run", "worktree-remove"));
        assert!(fixture
            .repo
            .path()
            .join(".dev/plans/archive.prompt.md")
            .is_file());
        assert!(!fixture
            .repo
            .path()
            .join(".git/gal/archive/v1/verified")
            .join(format!("{id}.json"))
            .exists());
    }
}

#[test]
fn runtime_attempt_manifest_is_distinct_from_store_manifest() {
    let fixture = Fixture::new();
    let spec = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/input.spec.md");
    fs::write(&spec, "input task spec").unwrap();
    fs::write(fixture.repo.path().join(".dev/pipeline/archive/attempt.manifest.json"), json!({"attempt_id":"attempt-one","spec_path":spec,"spec_sha256":digest_bytes(b"input task spec")}).to_string()).unwrap();
    let content = json!({"plan_id":"archive"});
    EvidenceStore::open(&fixture.repo.path().join(".git"))
        .unwrap()
        .publish(&EvidenceRecord {
            schema_version: 1,
            event_id: "run".into(),
            operation_id: "archive-run".into(),
            run_id: "archive-run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "run".into(),
            source_kind: "run".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    let output = fixture.archive("worktree-remove");
    assert!(fixture
        .verify(
            &field(&output, "archive_proof_id"),
            &field(&output, "source_set_id"),
            "archive-run",
            "worktree-remove"
        )
        .status
        .success());
}

#[test]
fn json_sources_keep_structure_and_old_receipt_versions_with_redaction() {
    let fixture = Fixture::new();
    let receipt = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/finalize-check.receipt.md");
    fs::write(&receipt, "new receipt").unwrap();
    fixture.publish("old-receipt", json!({"receipt_path":receipt,"receipt_text":"original receipt", "receipt_sha256":digest_bytes(b"original receipt"),"headers":{"Authorization":"Bearer old-header"},"raw_bytes":b"password=byte-secret".to_vec(),"command":["tool","--api-key","argument-secret"],"diagnostics":{"exit_code":1,"stderr":"original diagnostic"}}));
    let output = fixture.archive("worktree-remove");
    let proof = fixture.proof(&field(&output, "archive_proof_id"));
    let source = proof["archive_set"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| {
            source["path"]
                .as_str()
                .unwrap()
                .ends_with("old-receipt.record.json")
        })
        .unwrap();
    let archived: Value = serde_json::from_str(source["content"].as_str().unwrap()).unwrap();
    assert_eq!(archived["content"]["receipt_text"], "original receipt");
    assert_eq!(
        archived["content"]["headers"]["Authorization"],
        "<redacted>"
    );
    assert_eq!(
        archived["content"]["diagnostics"]["stderr"],
        "original diagnostic"
    );
    assert_eq!(archived["content"]["diagnostics"]["exit_code"], 1);
    let raw: Vec<u8> = serde_json::from_value(archived["content"]["raw_bytes"].clone()).unwrap();
    assert_eq!(String::from_utf8(raw).unwrap(), "password=<redacted>");
    assert_eq!(archived["content"]["command"][2], "<redacted>");
}

#[test]
fn main_cleanup_consumes_verified_proof_and_keeps_terminal_closeout() {
    let fixture = Fixture::new();
    let id = fixture.main_proof();
    fixture.remove_plans();
    let output = fixture.clean(&id);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let terminal = fixture.terminal(&output, "completed");
    assert_eq!(terminal["cleanup_result"], "removed");
    let closeout: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .repo
                .path()
                .join(".git/gal/archive/v1/closeout")
                .join(format!("{id}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(closeout["cleanup_result"], "removed");
    assert_eq!(closeout["terminal_operation_id"], terminal["operation_id"]);
    assert!(!fixture.repo.path().join(".dev/pipeline/archive").exists());
    assert_eq!(fixture.proof(&id)["prior_proof"], Value::Null);
    assert!(fixture.proof(&id)["archive_set"]
        .as_array()
        .unwrap()
        .iter()
        .any(|source| source["path"]
            .as_str()
            .unwrap()
            .ends_with("archive.prompt.md")
            && source["content"]
                .as_str()
                .unwrap()
                .contains("requirements and criteria")));
}

#[test]
fn cleanup_binds_only_reconstructible_committed_plan_deletions() {
    for extra_change in ["none", "program", "state", "archived-plan"] {
        let fixture = Fixture::new();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(fixture.repo.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["checkout", "-b", "main"]);
        git(&["config", "user.name", "Archive Test"]);
        git(&["config", "user.email", "archive@example.invalid"]);
        git(&["config", "core.autocrlf", "false"]);
        git(&["config", "commit.gpgsign", "false"]);
        let state_before = "# State\n\n## Active Plans\n\n| Plan | File | Plan Phase | Last Activity |\n| --- | --- | --- | --- |\n| `archive` | `.dev/plans/archive.prompt.md` | DONE | 2026-11-16 |\n\n## Recent Close-outs\n\n| Date | Plan | Landing | Result |\n| --- | --- | --- | --- |\n";
        fs::write(fixture.repo.path().join(".dev/state.md"), state_before).unwrap();
        git(&["add", ".dev/state.md"]);
        git(&["add", ".dev/plans"]);
        git(&["commit", "-qm", "archive input"]);
        let landing = git(&["rev-parse", "HEAD"]);
        let id = fixture.main_proof();
        if extra_change == "archived-plan" {
            fs::write(
                fixture.repo.path().join(".dev/plans/archive.md"),
                "Changed after archive\n",
            )
            .unwrap();
            git(&["add", ".dev/plans/archive.md"]);
            git(&["commit", "-qm", "change archived plan"]);
        }
        let base = git(&["rev-parse", "HEAD"]);
        fixture.remove_plans();
        let state_after = state_before.replace(
            "| `archive` | `.dev/plans/archive.prompt.md` | DONE | 2026-11-16 |\n",
            "",
        );
        fs::write(
            fixture.repo.path().join(".dev/state.md"),
            format!("{state_after}| 2026-11-16 | archive | {landing} | ABSORBED |\n"),
        )
        .unwrap();
        git(&["add", ".dev/state.md"]);
        if extra_change == "program" {
            fs::write(fixture.repo.path().join("reader.rs"), "fn reader() {}\n").unwrap();
            git(&["add", "reader.rs"]);
        }
        if extra_change == "state" {
            fs::write(fixture.repo.path().join(".dev/state.md"),
                format!("{state_after}| 2026-11-16 | archive | {landing} | ABSORBED |\n\n## Global Decisions\nUnrelated decision\n")).unwrap();
            git(&["add", ".dev/state.md"]);
        }
        git(&["add", "-u", ".dev/plans"]);
        git(&["commit", "-qm", "close archived plan"]);
        if extra_change == "state" {
            assert!(git(&["show", "HEAD:.dev/state.md"]).contains("Unrelated decision"));
        }
        let head = git(&["rev-parse", "HEAD"]);
        let output = fixture.clean(&id);
        let terminal = fixture.terminal(&output, "completed");
        let closeout: Value = serde_json::from_slice(
            &fs::read(
                fixture
                    .repo
                    .path()
                    .join(".git/gal/archive/v1/closeout")
                    .join(format!("{id}.json")),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(terminal["cleanup_result"], "removed");
        assert_eq!(
            terminal["verification_close_range"],
            closeout["verification_close_range"]
        );
        if extra_change != "none" {
            assert!(
                terminal["verification_close_range"].is_null(),
                "{extra_change}: {terminal}"
            );
        } else {
            let binding = &terminal["verification_close_range"];
            assert_eq!(binding["base"], base);
            assert_eq!(binding["head"], head);
            assert_eq!(binding["plan_scope"], "archive");
            assert_eq!(
                binding["archive_source_set_id"],
                fixture.proof(&id)["source_set_id"]
            );
            assert_eq!(binding["plan_paths"].as_array().unwrap().len(), 2);
        }
    }
}

#[test]
fn cleanup_refusals_terminate_operations_and_keep_runtime_sources() {
    use fs2::FileExt;
    for change in [
        "added",
        "runtime-lock",
        "written",
        "missing",
        "unverified",
        "old-boundary",
        "usage-lock",
        "evidence-lock",
        "operation-lock",
        "coordinator",
        "prompt",
        "reopened",
        "active-plan",
        "active-research",
        "other-run",
        "corrupt",
        "closeout-write",
    ] {
        let fixture = Fixture::new();
        let archived = fixture.archive(if change == "old-boundary" {
            "worktree-remove"
        } else {
            "pipeline-clean"
        });
        let id = field(&archived, "archive_proof_id");
        if change != "unverified" {
            field(
                &fixture.verify(
                    &id,
                    &field(&archived, "source_set_id"),
                    "archive-run",
                    if change == "old-boundary" {
                        "worktree-remove"
                    } else {
                        "pipeline-clean"
                    },
                ),
                "terminal_operation_id",
            );
        }
        fixture.remove_plans();
        let runtime = fixture.repo.path().join(".dev/pipeline/archive");
        let lock_path = match change {
            "usage-lock" => Some(".git/gal/usage/v1/archive-run/.lock"),
            "evidence-lock" => Some(".git/gal/evidence/v1/archive-run/.lock"),
            "operation-lock" => Some(".git/gal/evidence/v1/.operation-lock"),
            _ => None,
        };
        let _writer = lock_path.map(|path| {
            let file = fs::OpenOptions::new()
                .write(true)
                .open(fixture.repo.path().join(path))
                .unwrap();
            file.lock_exclusive().unwrap();
            file
        });
        match change {
            "added" => fs::write(runtime.join("unarchived.txt"), "new source").unwrap(),
            "runtime-lock" => fs::write(runtime.join(".lock"), "unarchived lock").unwrap(),
            "written" => fs::write(fixture.repo.path().join(".dev/mistake-register.md"), "changed").unwrap(),
            "missing" => fs::remove_file(runtime.join("preflight.receipt.md")).unwrap(),
            "coordinator" => fs::write(runtime.join("coordinator.json"), r#"{"accounting_run":{"run_id":"archive-run"},"active_attempt":{"attempt_id":"busy"}}"#).unwrap(),
            "prompt" => {
                let directory = fixture.repo.path().join(".dev/pipeline/.locks/prompt-writers");
                fs::create_dir_all(&directory).unwrap();
                fs::write(directory.join("writer.lock"), format!("prompt={}\n", fixture.repo.path().join(".dev/plans/archive.prompt.md").display())).unwrap();
            }
            "reopened" => fs::remove_file(fixture.repo.path().join(".git/gal/usage/v1/archive-run/.closed")).unwrap(),
            "active-plan" => fs::write(fixture.repo.path().join(".dev/plans/archive.md"), "# Active").unwrap(),
            "active-research" => {
                fs::create_dir_all(fixture.repo.path().join(".dev/research")).unwrap();
                fs::write(fixture.repo.path().join(".dev/research/archive.md"), "# Active").unwrap();
            }
            "other-run" => fs::write(runtime.join("preflight.receipt.md"), "run_id: another-run\n").unwrap(),
            "corrupt" => fs::write(fixture.proof_path(&id), "{}").unwrap(),
            "closeout-write" => {
                let path = fixture.repo.path().join(".git/gal/archive/v1/closeout").join(format!("{id}.json"));
                fs::remove_file(&path).unwrap();
                fs::create_dir(path).unwrap();
            }
            _ => {}
        }
        let output = fixture.clean(&id);
        let terminal = fixture.terminal(&output, "refused");
        assert_eq!(terminal["cleanup_result"], "refused", "{change}");
        refused(output);
        assert!(runtime.is_dir(), "{change}");
        if change == "added" {
            let closeout: Value = serde_json::from_slice(
                &fs::read(
                    fixture
                        .repo
                        .path()
                        .join(".git/gal/archive/v1/closeout")
                        .join(format!("{id}.json")),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(closeout["cleanup_result"], "refused");
            assert_eq!(closeout["terminal_operation_id"], terminal["operation_id"]);
        }
    }
}

#[test]
fn cleanup_requires_both_flags_and_refuses_unreadable_associations() {
    let fixture = Fixture::new();
    fixture.remove_plans();
    for args in [
        vec!["--run", "archive-run"],
        vec!["--archive-proof", "proof"],
    ] {
        let mut command = vec!["pipeline-clean", ".dev/plans/archive.prompt.md"];
        command.extend(args);
        let output = fixture.call(&command);
        assert_eq!(output.status.code(), Some(64));
    }
    fs::create_dir_all(fixture.repo.path().join(".git/gal/evidence")).unwrap();
    fs::write(
        fixture.repo.path().join(".git/gal/evidence/v1"),
        "unreadable store",
    )
    .unwrap();
    refused(fixture.call(&["pipeline-clean", ".dev/plans/archive.prompt.md"]));
    assert!(fixture.repo.path().join(".dev/pipeline/archive").is_dir());
    assert!(!fixture
        .repo
        .path()
        .join(".git/gal/archive/v1/operations")
        .exists());
}

#[test]
fn main_archive_write_failure_preserves_plan_and_runtime_sources() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.repo.path().join(".git/gal/archive/v1")).unwrap();
    fs::write(
        fixture.repo.path().join(".git/gal/archive/v1/proofs"),
        "blocked",
    )
    .unwrap();
    refused(fixture.archive("pipeline-clean"));
    let output = fixture.clean(&"0".repeat(64));
    fixture.terminal(&output, "refused");
    refused(output);
    assert!(fixture
        .repo
        .path()
        .join(".dev/plans/archive.prompt.md")
        .is_file());
    assert!(fixture.repo.path().join(".dev/plans/archive.md").is_file());
    assert!(fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/preflight.receipt.md")
        .is_file());
}

#[test]
fn worktree_then_main_cleanup_preserves_evidence_and_usage_identities() {
    use pipeline::usage::{ObservationRecord, SnapshotEvidence, UsageStore};
    let fixture = Fixture::new();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(fixture.repo.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    let worktree = fixture.external.path().join("worktree");
    git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "archive-feature",
        worktree.to_str().unwrap(),
    ]);
    fs::create_dir_all(worktree.join(".dev/plans")).unwrap();
    fs::create_dir_all(worktree.join(".dev/pipeline/archive")).unwrap();
    for path in [
        ".dev/plans/archive.md",
        ".dev/plans/archive.prompt.md",
        ".dev/pipeline/archive/preflight.receipt.md",
        ".dev/mistake-register.md",
    ] {
        fs::copy(fixture.repo.path().join(path), worktree.join(path)).unwrap();
    }
    fixture.publish(
        "preserved-event",
        json!({"diagnostic":"failure and correction evidence"}),
    );
    let usage = UsageStore::open(&fixture.repo.path().join(".git")).unwrap();
    let observation = ObservationRecord {
        observation_id: "observation-original".into(),
        observation: serde_json::from_value(json!({})).unwrap(),
    };
    let evidence = SnapshotEvidence {
        schema_version: 1,
        snapshot_id: "snapshot-original".into(),
        run_id: "archive-run".into(),
        cutoff_unix_ms: 1,
        observations: vec![observation],
        intervals: vec![],
    };
    usage.publish(&evidence).unwrap();
    let before = usage
        .list_page::<SnapshotEvidence>("archive-run", None, 10)
        .unwrap()
        .entries;
    let event_before = EvidenceStore::open(&fixture.repo.path().join(".git"))
        .unwrap()
        .read("archive-run", "preserved-event")
        .unwrap();
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gal"))
            .args(args)
            .current_dir(&worktree)
            .output()
            .unwrap()
    };
    let archived = call(&[
        "finalize-check",
        ".dev/plans/archive.prompt.md",
        "--archive",
        "--run",
        "archive-run",
        "--source-worktree",
        worktree.to_str().unwrap(),
        "--boundary",
        "worktree-remove",
    ]);
    let prior = field(&archived, "archive_proof_id");
    field(
        &call(&[
            "finalize-check",
            "--verify-archive",
            "--archive-proof",
            &prior,
            "--run",
            "archive-run",
            "--source-worktree",
            worktree.to_str().unwrap(),
            "--source-set",
            &field(&archived, "source_set_id"),
            "--boundary",
            "worktree-remove",
        ]),
        "terminal_operation_id",
    );
    git(&["worktree", "remove", "--force", worktree.to_str().unwrap()]);
    assert!(!worktree.exists());
    let archived = fixture.call(&[
        "finalize-check",
        ".dev/plans/archive.prompt.md",
        "--archive",
        "--run",
        "archive-run",
        "--source-worktree",
        fixture.repo.path().to_str().unwrap(),
        "--boundary",
        "pipeline-clean",
        "--prior-proof",
        &prior,
    ]);
    let id = field(&archived, "archive_proof_id");
    field(
        &fixture.verify(
            &id,
            &field(&archived, "source_set_id"),
            "archive-run",
            "pipeline-clean",
        ),
        "terminal_operation_id",
    );
    assert_eq!(fixture.proof(&id)["prior_proof"], prior);
    fixture.remove_plans();
    let cleaned = fixture.clean(&id);
    field(&cleaned, "terminal_operation_id");
    fixture.terminal(&cleaned, "completed");
    assert_eq!(
        usage
            .list_page::<SnapshotEvidence>("archive-run", None, 10)
            .unwrap()
            .entries,
        before
    );
    assert_eq!(
        usage
            .read::<SnapshotEvidence>("archive-run", "snapshot-original")
            .unwrap(),
        evidence
    );
    let event_after = EvidenceStore::open(&fixture.repo.path().join(".git"))
        .unwrap()
        .read("archive-run", "preserved-event")
        .unwrap();
    assert_eq!(event_after.event_id, event_before.event_id);
    assert_eq!(event_after.content_hash, event_before.content_hash);
    assert!(fixture.proof(&prior)["archive_set"]
        .as_array()
        .unwrap()
        .iter()
        .any(|source| source["content"]
            .as_str()
            .is_some_and(|content| content.contains("preserved-event"))));
}

#[test]
fn cleanup_proof_refuses_a_linked_runtime_directory() {
    use gal_foundation::platform::{create_dir_link, remove_dir_link};
    let fixture = Fixture::new();
    let id = fixture.main_proof();
    fixture.remove_plans();
    let runtime = fixture
        .repo
        .path()
        .join(".dev")
        .join("pipeline")
        .join("archive");
    let saved = fixture.external.path().join("saved-runtime");
    fs::rename(&runtime, &saved).unwrap();
    create_dir_link(&saved, &runtime).unwrap();
    let output = fixture.clean(&id);
    fixture.terminal(&output, "refused");
    refused(output);
    assert!(saved.join("preflight.receipt.md").is_file());
    remove_dir_link(&runtime).unwrap();
}

#[test]
fn cleanup_accepts_proof_flags_in_either_order() {
    let fixture = Fixture::new();
    let id = fixture.main_proof();
    fixture.remove_plans();
    let output = fixture.call(&[
        "pipeline-clean",
        ".dev/plans/archive.prompt.md",
        "--archive-proof",
        &id,
        "--run",
        "archive-run",
    ]);
    field(&output, "terminal_operation_id");
    fixture.terminal(&output, "completed");
}

#[test]
fn refused_cleanup_revokes_changed_sources_even_if_original_bytes_are_restored() {
    let fixture = Fixture::new();
    let id = fixture.main_proof();
    fixture.remove_plans();
    let path = fixture.repo.path().join(".dev/mistake-register.md");
    let original = fs::read(&path).unwrap();
    fs::write(&path, "changed source").unwrap();
    refused(fixture.clean(&id));
    fs::write(path, original).unwrap();
    let output = fixture.clean(&id);
    fixture.terminal(&output, "refused");
    assert!(String::from_utf8_lossy(&output.stderr).contains("archive proof revoked"));
    refused(output);
    assert!(fixture.repo.path().join(".dev/pipeline/archive").is_dir());
}

#[cfg(windows)]
#[test]
fn filesystem_cleanup_failure_is_recorded_and_keeps_the_locked_source() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let id = fixture.main_proof();
    fixture.remove_plans();
    let receipt = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/preflight.receipt.md");
    let _reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&receipt)
        .unwrap();
    let output = fixture.clean(&id);
    fixture.terminal(&output, "refused");
    refused(output);
    assert!(receipt.is_file());
    let closeout: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .repo
                .path()
                .join(".git/gal/archive/v1/closeout")
                .join(format!("{id}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(closeout["cleanup_result"], "refused");
}

#[test]
fn finalize_contract_and_workflow_locales_cover_both_deletion_boundaries() {
    let contract =
        include_str!("../../../plugins/gal-core/commands/gal-finalize/SKILL.template.md");
    let main = contract
        .split_once("### Sequence 5")
        .map(|(_, main)| main)
        .unwrap()
        .split("### Sequence 6")
        .next()
        .unwrap();
    let archive = main.find("--archive --run <run-id>").unwrap();
    let verify = main
        .find("--verify-archive --archive-proof <main-proof-id>")
        .unwrap();
    let cleanup = main.find("pipeline-clean .dev/plans/<slug>.prompt.md --run <run-id> --archive-proof <main-proof-id>").unwrap();
    assert!(archive < verify && verify < cleanup);
    assert!(main.contains("--prior-proof <worktree-proof-id>"));
    assert!(main.contains("no `run_id:` line"));
    assert!(main.contains("two-argument `gal pipeline-clean .dev/plans/<slug>.prompt.md`"));
    assert!(main.contains("manual cleanup to the owner"));
    for doc in [
        include_str!("../../../docs/workflows.md"),
        include_str!("../../../docs/i18n/zh-Hant/workflows.zh-Hant.md"),
        include_str!("../../../docs/i18n/ja/workflows.ja.md"),
    ] {
        for required in [
            "--boundary worktree-remove",
            "--boundary pipeline-clean",
            "--verify-archive",
            "--archive-proof <main-proof-id>",
            "gal usage correction --input <json-path>",
            "unavailable",
            "terminal_operation_id:",
            "run_id:",
        ] {
            assert!(doc.contains(required), "missing {required}");
        }
    }
}

fn committed_plan_fixture() -> (Fixture, String) {
    let fixture = Fixture::new();
    fixture.write_archived_plan("archive.md", "source before base\n");
    fixture.commit_plans(&["add", "-f", ".dev/plans"]);
    fixture.commit_plans(&["commit", "-q", "-m", "plans"]);
    let base = fixture.commit_plans(&["rev-parse", "HEAD"]);
    (fixture, base)
}

impl Fixture {
    fn write_archived_plan(&self, name: &str, text: &str) {
        fs::write(self.repo.path().join(".dev/plans").join(name), text).unwrap();
    }

    fn commit_plans(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(self.repo.path())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn publish_recorded_versions(&self, id: &str, kind: &str, content: Value) {
        EvidenceStore::open(&self.repo.path().join(".git"))
            .unwrap()
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: id.into(),
                operation_id: "archive-run".into(),
                run_id: "archive-run".into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "preflight".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    }

    fn recorded_version(&self, kind: &str, name: &str, text: &str) -> Value {
        let mut content = json!({});
        content[format!("{kind}_path")] = json!(self.repo.path().join(".dev/plans").join(name));
        content[format!("{kind}_sha256")] = json!(digest_bytes(text.as_bytes()));
        content
    }

    fn historical_digests(&self, proof: &str) -> Vec<String> {
        self.proof(proof)["archive_set"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|source| source["class"] == "historical")
            .map(|source| source["original_sha256"].as_str().unwrap().to_owned())
            .collect()
    }

    fn archived_and_verified(&self) -> String {
        let output = self.archive("pipeline-clean");
        let id = field(&output, "archive_proof_id");
        field(
            &self.verify(
                &id,
                &field(&output, "source_set_id"),
                "archive-run",
                "pipeline-clean",
            ),
            "terminal_operation_id",
        );
        id
    }

    fn refused_archive(&self, reason: &str) {
        let output = self.archive("pipeline-clean");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        refused(output);
        assert!(stderr.contains(reason), "{reason}: {stderr}");
    }
}

#[test]
fn historical_source_lifecycle() {
    // Two source and prompt versions: one committed before the base, one never committed.
    let (fixture, base) = committed_plan_fixture();
    let committed_prompt = "# Archive\nrequirements and criteria\n";
    let mut first = fixture.recorded_version("source", "archive.md", "source before base\n");
    let prompt_record = fixture.recorded_version("prompt", "archive.prompt.md", committed_prompt);
    for (key, value) in prompt_record.as_object().unwrap() {
        first[key] = value.clone();
    }
    first["git_base"] = json!(base);
    fixture.publish_recorded_versions("run", "run", first);
    let edited = "source edited after preflight\n";
    let mut second = fixture.recorded_version("source", "archive.md", edited);
    second["source_snapshot"] = json!(edited);
    fixture.publish_recorded_versions("criterion-manifest-two", "criterion-manifest", second);
    fixture.write_archived_plan("archive.md", "latest source\n");
    fixture.write_archived_plan("archive.prompt.md", "latest prompt\n");
    let proof = fixture.archived_and_verified();
    let digests = fixture.historical_digests(&proof);
    for text in ["source before base\n", edited, committed_prompt] {
        assert!(digests.contains(&digest_bytes(text.as_bytes())), "{text}");
    }
    fixture.remove_plans();
    assert!(fixture.clean(&proof).status.success());

    // A rewritten preflight receipt keeps the version the entry binding embeds.
    let fixture = Fixture::new();
    let receipt = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/preflight.receipt.md");
    let entry = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/entry-binding.json");
    let entry_receipt = fs::read_to_string(&receipt).unwrap();
    let mut binding =
        json!({"receipt_path":receipt,"receipt_sha256":digest_bytes(entry_receipt.as_bytes())});
    // An older binding without the text is accepted only while the receipt is unchanged.
    fs::write(&entry, serde_json::to_vec(&binding).unwrap()).unwrap();
    fixture.archived_and_verified();
    let fixture = Fixture::new();
    let receipt = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/preflight.receipt.md");
    let entry = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/entry-binding.json");
    binding["receipt_path"] = json!(receipt);
    fs::write(&entry, serde_json::to_vec(&binding).unwrap()).unwrap();
    fs::write(&receipt, "run_id: archive-run\nround: 2\n").unwrap();
    fixture.refused_archive("preflight.receipt.md");
    binding["receipt_text"] = json!(entry_receipt);
    fs::write(&entry, serde_json::to_vec(&binding).unwrap()).unwrap();
    let proof = fixture.archived_and_verified();
    assert!(fixture
        .historical_digests(&proof)
        .contains(&digest_bytes(entry_receipt.as_bytes())));

    // A missing version and a tampered snapshot both refuse and name the source.
    let fixture = Fixture::new();
    fixture.publish_recorded_versions(
        "run",
        "run",
        fixture.recorded_version("source", "archive.md", "unrecoverable\n"),
    );
    fixture.refused_archive("missing historical source versions");
    let fixture = Fixture::new();
    let mut tampered = fixture.recorded_version("prompt", "archive.prompt.md", "recorded\n");
    tampered["prompt_snapshot"] = json!("tampered\n");
    fixture.publish_recorded_versions("run", "run", tampered);
    fixture.refused_archive("historical source snapshot mismatch");

    // Live receipt, log, and spec digests stay strict.
    for kind in ["receipt", "log", "spec"] {
        let fixture = Fixture::new();
        let path = fixture.repo.path().join(".dev/pipeline/archive/live.md");
        fs::write(&path, "current\n").unwrap();
        let mut content = json!({});
        content[format!("{kind}_path")] = json!(path);
        content[format!("{kind}_sha256")] = json!(digest_bytes(b"recorded\n"));
        fixture.publish_recorded_versions("live-source", "run", content);
        fixture.refused_archive("registered source digest mismatch");
    }
}

/// A task with one terminated attempt and links inside its `red-proof` directory.
fn linked_task_fixture() -> (Fixture, PathBuf) {
    use gal_foundation::platform::create_dir_link;

    let fixture = Fixture::new();
    let task = [".dev", "pipeline", "archive", "task"]
        .iter()
        .fold(fixture.repo.path().to_path_buf(), |path, part| {
            path.join(part)
        });
    let auxiliary = task.join("red-proof");
    fs::create_dir_all(&auxiliary).unwrap();
    fs::write(auxiliary.join("probe.txt"), "probe\n").unwrap();
    fixture.record_attempt_state(&task, "completed");
    let external = fixture.external.path();
    fs::write(external.join("sentinel.txt"), "sentinel\n").unwrap();
    let gone = external.join("gone");
    fs::create_dir(&gone).unwrap();
    create_dir_link(&gone, &auxiliary.join("current")).unwrap();
    fs::remove_dir(&gone).unwrap();
    create_dir_link(external, &auxiliary.join("external")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(external.join("sentinel.txt"), auxiliary.join("file")).unwrap();
    #[cfg(windows)]
    let _unprivileged =
        std::os::windows::fs::symlink_file(external.join("sentinel.txt"), auxiliary.join("file"));
    (fixture, task)
}

impl Fixture {
    fn record_attempt_state(&self, task: &std::path::Path, state: &str) {
        fs::write(
            task.join("attempt.log"),
            format!("GAL-DISPATCH-LOG v1\nterminal_state:  {state}\n---STDOUT---\n"),
        )
        .unwrap();
    }

    fn assert_sentinel_unchanged(&self) {
        assert_eq!(
            fs::read_to_string(self.external.path().join("sentinel.txt")).unwrap(),
            "sentinel\n"
        );
    }
}

#[test]
fn link_descriptor_platform() {
    use gal_foundation::platform::{create_dir_link, remove_dir_link};

    // Terminated tasks complete archive, verify, and cleanup without touching targets.
    let (fixture, task) = linked_task_fixture();
    let proof = fixture.archived_and_verified();
    let sources = fixture.proof(&proof)["archive_set"]
        .as_array()
        .unwrap()
        .clone();
    let links: Vec<_> = sources
        .iter()
        .filter(|source| source["class"] == "link")
        .collect();
    assert!(links.len() >= 2, "{links:?}");
    for link in &links {
        assert!(link["content"].as_str().unwrap().contains("link_kind"));
    }
    assert!(!sources
        .iter()
        .any(|source| source["content"] == "sentinel\n"));
    fixture.remove_plans();
    let output = fixture.clean(&proof);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!task.exists());
    fixture.assert_sentinel_unchanged();

    // A retargeted node revokes the proof and keeps the scope.
    let (fixture, task) = linked_task_fixture();
    let proof = fixture.archived_and_verified();
    let link = task.join("red-proof").join("external");
    remove_dir_link(&link).unwrap();
    create_dir_link(&task, &link).unwrap();
    fixture.remove_plans();
    refused(fixture.clean(&proof));
    assert!(task.join("red-proof").join("probe.txt").exists());
    fixture.assert_sentinel_unchanged();

    // An attempt that is still running, or no attempt record, keeps the link refused.
    for state in [Some("started"), None] {
        let (fixture, task) = linked_task_fixture();
        match state {
            Some(state) => fixture.record_attempt_state(&task, state),
            None => fs::remove_file(task.join("attempt.log")).unwrap(),
        }
        fixture.refused_archive("nonterminated or undeterminable attempt");
        fixture.assert_sentinel_unchanged();
    }

    // Links outside the auxiliary directory, including the directory itself, stay refused.
    for name in ["task/outside", "other/red-proof", "outside"] {
        let (fixture, task) = linked_task_fixture();
        let other = task.parent().unwrap().join("other");
        fs::create_dir_all(&other).unwrap();
        fixture.record_attempt_state(&other, "completed");
        let outside = name
            .split('/')
            .fold(task.parent().unwrap().to_path_buf(), |path, part| {
                path.join(part)
            });
        create_dir_link(fixture.external.path(), &outside).unwrap();
        fixture.refused_archive("archive path contains a link");
        fixture.assert_sentinel_unchanged();
    }

    // A link named as a required source, or an open writer, stays refused.
    let (fixture, task) = linked_task_fixture();
    fixture.publish(
        "linked-source",
        json!({"output_path":task.join("red-proof").join("external")}),
    );
    fixture.refused_archive("archive path contains a link");
    let (fixture, _) = linked_task_fixture();
    EvidenceStore::open(&fixture.repo.path().join(".git"))
        .unwrap()
        .publish(&EvidenceRecord {
            schema_version: 1,
            event_id: "open-writer".into(),
            operation_id: "op-0123456789abcdef".into(),
            run_id: "archive-run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "operation-begin".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: digest_bytes(b"{}"),
            content: json!({}),
        })
        .unwrap();
    fixture.refused_archive("active writer");
    fixture.assert_sentinel_unchanged();
}

#[test]
fn closure_scope_worktree() {
    let fixture = Fixture::new();
    let root = fixture.repo.path();
    for name in ["second.md", "second.prompt.md"] {
        fixture.write_archived_plan(name, "# Second\nrequirements and criteria\n");
    }
    let second = root.join(".dev/pipeline/second");
    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("preflight.receipt.md"), "run_id: second-run\n").unwrap();
    let source = root.to_str().unwrap();
    let begin = |invocation: &str| {
        fixture.call(&[
            "usage",
            "begin",
            "--phase",
            "planning",
            "--invocation",
            invocation,
            "--worktree",
            source,
            "--host",
            "claude",
        ])
    };
    let gate = |scope: &str| {
        let prompt = format!(".dev/plans/{scope}.prompt.md");
        let output = fixture.call(&["finalize-check", &prompt, "--hygiene-only"]);
        String::from_utf8_lossy(&output.stderr).contains("Closed:")
    };
    let archive_second = |boundary: &str| {
        let output = fixture.call(&[
            "finalize-check",
            ".dev/plans/second.prompt.md",
            "--archive",
            "--run",
            "second-run",
            "--source-worktree",
            source,
            "--boundary",
            boundary,
        ]);
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        field(
            &fixture.verify(&id, &set, "second-run", boundary),
            "terminal_operation_id",
        );
        id
    };

    // A main archive closes its own plan scope only.
    let first = fixture.archived_and_verified();
    let marker = fixture.proof(&first)["closure_markers"]
        .as_object()
        .unwrap()
        .keys()
        .find(|path| path.contains("closures"))
        .unwrap()
        .clone();
    let marker: Value = serde_json::from_slice(&fs::read(marker).unwrap()).unwrap();
    assert_eq!(marker["boundary"], "pipeline-clean");
    assert!(gate("archive"));
    assert!(!gate("second"));
    let finish = |invocation: &str| {
        let operation = field(&begin(invocation), "operation_id");
        let output = fixture.call(&[
            "usage",
            "end",
            "--operation",
            &operation,
            "--status",
            "completed",
        ]);
        assert!(output.status.success());
    };
    finish("after-main");
    archive_second("pipeline-clean");
    finish("after-second");

    // A worktree archive closes every scope and calls without a scope.
    archive_second("worktree-remove");
    assert!(gate("unrelated"));
    let output = begin("after-removal");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Closed"));
}

#[test]
fn rearchive_keeps_whole_worktree_closure() {
    let fixture = Fixture::new();
    let source = fixture.repo.path().to_str().unwrap();
    for boundary in ["worktree-remove", "pipeline-clean"] {
        let output = fixture.archive(boundary);
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        field(
            &fixture.verify(&id, &set, "archive-run", boundary),
            "terminal_operation_id",
        );
        let other = fixture.call(&[
            "finalize-check",
            ".dev/plans/unrelated.prompt.md",
            "--hygiene-only",
        ]);
        assert!(
            String::from_utf8_lossy(&other.stderr).contains("Closed:"),
            "{boundary}"
        );
        let output = fixture.call(&[
            "usage",
            "begin",
            "--phase",
            "planning",
            "--invocation",
            boundary,
            "--worktree",
            source,
            "--host",
            "claude",
        ]);
        assert!(!output.status.success(), "{boundary}");
    }
}

#[test]
fn unowned_open_writer_blocks_archive() {
    // An open operation whose only receipt names another scope belongs to that scope.
    let fixture = Fixture::new();
    let operation = "op-00000000000000f1";
    for (event_id, kind, content) in [
        (
            operation,
            "operation-begin",
            json!({"run_id":null,"worktree":fixture.repo.path()}),
        ),
        (
            "foreign-receipt",
            "verification-expected",
            json!({"receipt_path":".dev/pipeline/other-plan/gate.receipt.md"}),
        ),
    ] {
        EvidenceStore::open(&fixture.repo.path().join(".git"))
            .unwrap()
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: event_id.into(),
                operation_id: operation.into(),
                run_id: "entry-00000000000000f1".into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "receipt-verification".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    }
    fs::create_dir_all(fixture.repo.path().join(".dev/pipeline/other-plan")).unwrap();
    fixture.archived_and_verified();

    for boundary in ["pipeline-clean", "worktree-remove"] {
        let fixture = Fixture::new();
        // The operation names no run, no receipt, and no owner process.
        let output = fixture.call(&[
            "usage",
            "begin",
            "--phase",
            "planning",
            "--invocation",
            "unowned",
            "--worktree",
            fixture.repo.path().to_str().unwrap(),
            "--host",
            "claude",
        ]);
        let operation = field(&output, "operation_id");
        fixture.refused_archive("active writer");
        assert!(fixture
            .call(&[
                "usage",
                "end",
                "--operation",
                &operation,
                "--status",
                "completed",
            ])
            .status
            .success());
        let output = fixture.archive(boundary);
        let proof = field(&output, "archive_proof_id");
        assert!(!fixture
            .proof(&proof)
            .to_string()
            .contains(operation.strip_prefix("op-").unwrap()));
    }
}

#[test]
fn finalize_writer_order() {
    for boundary in ["worktree-remove", "pipeline-clean"] {
        let fixture = Fixture::new();
        let output = fixture.call(&[
            "usage",
            "begin",
            "--phase",
            "finalize",
            "--run",
            "archive-run",
            "--worktree",
            fixture.repo.path().to_str().unwrap(),
            "--host",
            "claude",
        ]);
        let operation = field(&output, "operation_id");
        // The operation names no owner process and still counts as a writer.
        fixture.refused_archive("active writer");
        let end = fixture.call(&[
            "usage",
            "end",
            "--operation",
            &operation,
            "--status",
            "completed",
        ]);
        assert_eq!(field(&end, "terminal_operation_id"), operation);
        let output = fixture.archive(boundary);
        let id = field(&output, "archive_proof_id");
        field(
            &fixture.verify(
                &id,
                &field(&output, "source_set_id"),
                "archive-run",
                boundary,
            ),
            "terminal_operation_id",
        );
    }

    // The finalize contract ends the operation before each archive boundary.
    let contract =
        include_str!("../../../plugins/gal-core/commands/gal-finalize/SKILL.template.md");
    for (section, next, completed_writes, archive) in [
        (
            "### Sequence 4",
            "### Sequence 5",
            "Complete every write to the source worktree first",
            "--boundary worktree-remove",
        ),
        (
            "#### Main archive before plan deletion",
            "#### Sequence 5 close",
            "finish main's hygiene-only receipt and closeout data before archiving",
            "--boundary pipeline-clean",
        ),
    ] {
        let text = contract
            .split_once(section)
            .unwrap()
            .1
            .split(next)
            .next()
            .unwrap();
        let writes = text.find(completed_writes).unwrap();
        let end = text
            .find("gal usage end --operation <operation-id> --status completed")
            .unwrap();
        let archived = text.find("--archive --run <run-id>").unwrap();
        assert!(writes < end && end < archived, "{section}");
        assert!(text.contains(archive), "{section}");
    }
    let closing = contract.split_once("### Sequence 6").unwrap().1;
    assert!(!closing
        .split("## Step 4")
        .next()
        .unwrap()
        .contains("--status completed"));
}

/// A linked worktree whose run was archived and verified before the worktree was removed. The
/// main checkout holds no preflight receipt for the run.
fn removed_worktree_closeout() -> (Fixture, PathBuf, String) {
    let fixture = Fixture::new();
    fixture.commit_plans(&["commit", "--allow-empty", "-qm", "initial"]);
    let worktree = fixture.external.path().join("worktree");
    fixture.commit_plans(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "closeout-feature",
        worktree.to_str().unwrap(),
    ]);
    fs::create_dir_all(worktree.join(".dev/plans")).unwrap();
    fs::create_dir_all(worktree.join(".dev/pipeline/archive")).unwrap();
    for path in [
        ".dev/plans/archive.md",
        ".dev/plans/archive.prompt.md",
        ".dev/pipeline/archive/preflight.receipt.md",
        ".dev/mistake-register.md",
    ] {
        fs::copy(fixture.repo.path().join(path), worktree.join(path)).unwrap();
    }
    let worktree = fs::canonicalize(worktree).unwrap();
    // Records that name worktree paths, including a source version that later changed.
    let source = worktree.join(".dev").join("plans").join("archive.md");
    let receipt = worktree
        .join(".dev")
        .join("pipeline")
        .join("archive")
        .join("preflight.receipt.md");
    let recorded = "# Archive\nrequirements and criteria\n";
    fixture.publish_recorded_versions(
        "run",
        "run",
        json!({"source_path":source,"source_sha256":digest_bytes(recorded.as_bytes()),
            "source_snapshot":recorded}),
    );
    fs::write(&source, "# Archive\nlater round\n").unwrap();
    fixture.publish("worktree-receipts", json!({"required_receipts":[receipt]}));
    // Relative paths that the worktree recorded, while main holds other files of the same names.
    let shared = worktree.join(".dev").join("shared");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("relative.log"), "worktree log\n").unwrap();
    fs::create_dir_all(fixture.repo.path().join(".dev/shared")).unwrap();
    for name in ["relative.log", "relative.receipt.md"] {
        fs::write(
            fixture.repo.path().join(".dev/shared").join(name),
            "unrelated main file\n",
        )
        .unwrap();
    }
    fixture.publish(
        "relative-records",
        json!({"log_path":".dev/shared/relative.log",
            "log_sha256":digest_bytes(b"worktree log\n"),
            "gate":{"receipt_path":".dev/shared/relative.receipt.md",
                "receipt_text":"worktree receipt\n",
                "receipt_sha256":digest_bytes(b"worktree receipt\n")}}),
    );
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gal"))
            .args(args)
            .current_dir(&worktree)
            .output()
            .unwrap()
    };
    let spelled = worktree.to_str().unwrap();
    let archived = call(&[
        "finalize-check",
        ".dev/plans/archive.prompt.md",
        "--archive",
        "--run",
        "archive-run",
        "--source-worktree",
        spelled,
        "--boundary",
        "worktree-remove",
    ]);
    let prior = field(&archived, "archive_proof_id");
    field(
        &call(&[
            "finalize-check",
            "--verify-archive",
            "--archive-proof",
            &prior,
            "--run",
            "archive-run",
            "--source-worktree",
            spelled,
            "--source-set",
            &field(&archived, "source_set_id"),
            "--boundary",
            "worktree-remove",
        ]),
        "terminal_operation_id",
    );
    fixture.commit_plans(&["worktree", "remove", "--force", spelled]);
    assert!(!worktree.exists());
    fs::remove_file(
        fixture
            .repo
            .path()
            .join(".dev/pipeline/archive/preflight.receipt.md"),
    )
    .unwrap();
    (fixture, worktree, prior)
}

impl Fixture {
    fn archive_with_prior(&self, run: &str, plan: &str, prior: Option<&str>) -> Output {
        let target = format!(".dev/plans/{plan}.prompt.md");
        let mut args = vec![
            "finalize-check",
            &target,
            "--archive",
            "--run",
            run,
            "--source-worktree",
            self.repo.path().to_str().unwrap(),
            "--boundary",
            "pipeline-clean",
        ];
        if let Some(prior) = prior {
            args.extend(["--prior-proof", prior]);
        }
        self.call(&args)
    }

    fn assert_main_sources_kept(&self) {
        for path in [
            ".dev/plans/archive.md",
            ".dev/plans/archive.prompt.md",
            ".dev/pipeline/archive",
        ] {
            assert!(self.repo.path().join(path).exists(), "{path}");
        }
    }
}

#[test]
fn main_closeout_lifecycle() {
    let (fixture, worktree, prior) = removed_worktree_closeout();
    let run_store = fixture.repo.path().join(".git/gal/evidence/v1/archive-run");
    let run_files = || {
        let mut files: Vec<_> = fs::read_dir(run_store.join("evidence"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        files.sort();
        files
    };
    let closed_run = run_files();
    // The main hygiene gate writes without reopening the closed run.
    let hygiene = fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/finalize-check.hygiene.receipt.md");
    fixture.call(&[
        "finalize-check",
        ".dev/plans/archive.prompt.md",
        "--hygiene-only",
    ]);
    assert!(hygiene.is_file());
    assert_eq!(run_files(), closed_run);
    let archived = fixture.archive_with_prior("archive-run", "archive", Some(&prior));
    let id = field(&archived, "archive_proof_id");
    field(
        &fixture.verify(
            &id,
            &field(&archived, "source_set_id"),
            "archive-run",
            "pipeline-clean",
        ),
        "terminal_operation_id",
    );
    let proof = fixture.proof(&id);
    assert_eq!(proof["prior_proof"], prior.as_str());
    // Removed paths carry the prior proof's items unchanged and stay out of the delete set.
    let earlier = fixture.proof(&prior);
    let removed = worktree.file_name().unwrap().to_str().unwrap();
    let referenced: Vec<_> = proof["archive_set"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|source| source["path"].as_str().unwrap().contains(removed))
        .collect();
    assert!(!referenced.is_empty());
    for source in &referenced {
        assert!(earlier["archive_set"].as_array().unwrap().contains(source));
    }
    assert!(!proof["to_delete_set"].to_string().contains(removed));
    let contents = proof["archive_set"].to_string();
    assert!(contents.contains("worktree log"));
    assert!(contents.contains("worktree receipt"));
    assert!(!contents.contains("unrelated main file"));
    assert_eq!(run_files(), closed_run);
    assert!(!fixture
        .repo
        .path()
        .join(".dev/pipeline/archive/preflight.receipt.md")
        .exists());
    fixture.remove_plans();
    let cleaned = fixture.clean(&id);
    field(&cleaned, "terminal_operation_id");
    fixture.terminal(&cleaned, "completed");
}

#[test]
fn prior_proof_denial_missing_or_wrong_identity() {
    let (fixture, _, prior) = removed_worktree_closeout();
    for (run, plan, prior) in [
        ("archive-run", "archive", None),
        ("other-run", "archive", Some(prior.as_str())),
    ] {
        refused(fixture.archive_with_prior(run, plan, prior));
        fixture.assert_main_sources_kept();
    }
    // Verification and cleanup of a main proof refuse another run.
    let (other, _, other_prior) = removed_worktree_closeout();
    let archived = other.archive_with_prior("archive-run", "archive", Some(&other_prior));
    let id = field(&archived, "archive_proof_id");
    let set = field(&archived, "source_set_id");
    refused(other.verify(&id, &set, "other-run", "pipeline-clean"));
    field(
        &other.verify(&id, &set, "archive-run", "pipeline-clean"),
        "terminal_operation_id",
    );
    for name in ["archive.md", "archive.prompt.md"] {
        fs::remove_file(other.repo.path().join(".dev/plans").join(name)).unwrap();
    }
    refused(other.call(&[
        "pipeline-clean",
        ".dev/plans/archive.prompt.md",
        "--run",
        "other-run",
        "--archive-proof",
        &id,
    ]));
    assert!(other.repo.path().join(".dev/pipeline/archive").exists());

    for name in ["other.md", "other.prompt.md"] {
        fixture.write_archived_plan(name, "# Other\n");
    }
    refused(fixture.archive_with_prior("archive-run", "other", Some(&prior)));
    refused(fixture.archive_with_prior("archive-run", "archive", Some(&"0".repeat(64))));
    // Cleanup without a proof never replaces the missing association.
    for name in ["archive.md", "archive.prompt.md"] {
        fs::rename(
            fixture.repo.path().join(".dev/plans").join(name),
            fixture.external.path().join(name),
        )
        .unwrap();
    }
    refused(fixture.call(&["pipeline-clean", ".dev/plans/archive.prompt.md"]));
    assert!(fixture.repo.path().join(".dev/pipeline/archive").exists());
    // The worktree proof alone still refuses it, without any closure marker.
    fs::remove_dir_all(fixture.repo.path().join(".git/gal/archive/v1/closures")).unwrap();
    refused(fixture.call(&["pipeline-clean", ".dev/plans/archive.prompt.md"]));
    assert!(fixture.repo.path().join(".dev/pipeline/archive").exists());

    // A main proof of the same run is not a worktree proof.
    let fixture = Fixture::new();
    let own = fixture.main_proof();
    refused(fixture.archive_with_prior("archive-run", "archive", Some(&own)));
    fixture.assert_main_sources_kept();
}

#[test]
fn prior_proof_denial_tampered_or_revoked() {
    for damage in ["proof", "unverified", "verification", "revoked", "closure"] {
        // Cleanup runs before any refused verification could revoke the main proof.
        for entry in ["cleanup", "archive-and-verify"] {
            let (fixture, _, prior) = removed_worktree_closeout();
            let archived = fixture.archive_with_prior("archive-run", "archive", Some(&prior));
            let id = field(&archived, "archive_proof_id");
            let set = field(&archived, "source_set_id");
            field(
                &fixture.verify(&id, &set, "archive-run", "pipeline-clean"),
                "terminal_operation_id",
            );
            let archive = fixture.repo.path().join(".git/gal/archive/v1");
            let record = format!("{prior}.json");
            match damage {
                "proof" => fs::write(fixture.proof_path(&prior), "{}").unwrap(),
                "unverified" => fs::remove_file(archive.join("verified").join(&record)).unwrap(),
                "verification" => fs::write(archive.join("verified").join(&record), "{}").unwrap(),
                "revoked" => {
                    fs::create_dir_all(archive.join("revoked")).unwrap();
                    fs::write(archive.join("revoked").join(&record), "{}").unwrap();
                }
                _ => {
                    let closure = fixture.proof(&prior)["closure_markers"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .find(|path| path.contains("closures"))
                        .unwrap()
                        .clone();
                    fs::write(closure, "{}").unwrap();
                }
            }
            // Archive, verify, and cleanup apply the same rule and keep the sources.
            if entry == "cleanup" {
                for name in ["archive.md", "archive.prompt.md"] {
                    fs::remove_file(fixture.repo.path().join(".dev/plans").join(name)).unwrap();
                }
                refused(fixture.clean(&id));
            } else {
                refused(fixture.archive_with_prior("archive-run", "archive", Some(&prior)));
                refused(fixture.verify(&id, &set, "archive-run", "pipeline-clean"));
                fixture.assert_main_sources_kept();
            }
            assert!(
                fixture.repo.path().join(".dev/pipeline/archive").exists(),
                "{damage} {entry}"
            );
        }
    }
}

/// Every file of the workflow state and the common stores, with its bytes.
fn written_state(root: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut state = std::collections::BTreeMap::new();
    let mut pending = vec![root.join(".dev"), root.join(".git/gal")];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            state.insert(path.clone(), Vec::new());
            pending.extend(
                fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else {
            let bytes = fs::read(&path).unwrap();
            state.insert(path, bytes);
        }
    }
    state
}

#[test]
fn preflight_on_archived_scope_refuses_without_writing() {
    for boundary in ["pipeline-clean", "worktree-remove"] {
        let fixture = Fixture::new();
        let output = fixture.archive(boundary);
        let id = field(&output, "archive_proof_id");
        let set = field(&output, "source_set_id");
        field(
            &fixture.verify(&id, &set, "archive-run", boundary),
            "terminal_operation_id",
        );
        let before = written_state(fixture.repo.path());

        for mode in [None, Some("--terminal-reverify")] {
            let mut args = vec!["pipeline-preflight", ".dev/plans/archive.prompt.md"];
            args.extend(mode);
            let output = fixture.call(&args);

            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(!output.status.success(), "{boundary} {mode:?}");
            assert!(
                stderr.contains("gal pipeline-preflight: Closed:"),
                "{boundary} {mode:?}: {stderr}"
            );
            let after = written_state(fixture.repo.path());
            let changed: Vec<_> = before
                .keys()
                .chain(after.keys())
                .filter(|path| before.get(*path) != after.get(*path))
                .collect();
            assert!(changed.is_empty(), "{boundary} {mode:?}: {changed:?}");
        }
    }
}
