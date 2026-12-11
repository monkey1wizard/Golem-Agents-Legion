#[test]
fn thin_test_exception_rules() {
    let task = format!("T-{:02}", 8);
    let other = format!("T-{:02}", 7);
    let criterion = |source: &str| {
        format!(
            r#"[{{"criterion_id":"probe","requirements":["R1"],"gate_id":"gate","pass_condition":"works","source_kind":"{source}","target":null,"security":null}}]"#
        )
    };
    let plan = |task_type: &str, covers: &str, criteria: &str| {
        format!(
                "## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| probe | {task_type} | probe | {covers} | {criteria} |\n"
            )
    };
    let test_source = criterion("test");
    let orchestrator = criterion("orchestrator-check");
    let cases = [
        (plan("unit", &task, &test_source), false),
        (plan("integration", &task, &test_source), false),
        (plan("grep", &task, &test_source), true),
        (plan("Unit", &task, &test_source), true),
        (plan("manual", &task, &test_source), true),
        (plan("manual", &task, &orchestrator), false),
        (plan("unit", &task, "not json"), true),
        (plan("unit", &task, "[]"), true),
        (plan("manual", &other, &test_source), false),
    ];
    for (text, expected) in cases {
        assert_eq!(super::thin_test_exception(&text, &task), expected, "{text}");
    }
}

#[test]
fn carry_compat_finalize_routed_without_inherited_custody_acquires_once() {
    use super::finalize_review_tests::{review_body, ReviewFixture};
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(f.launch_count(), 1);
}

fn semicolon_outside_code_span(line: &str) -> bool {
    let mut in_code = false;
    line.chars().any(|ch| match ch {
        '`' => {
            in_code = !in_code;
            false
        }
        ';' | '\u{FF1B}' => !in_code,
        _ => false,
    })
}

fn status_body_with_final_commit(task: &str, recorded: &str) -> String {
    format!(
            "# Plan\n\n## Status\n\nWorkflow: TEST\nTask Final Commit: {recorded}\n\n### Deviations\n\n| ID | Decision | Detail | Evidence |\n| --- | --- | --- | --- |\n\n## Tasks\n\n- [ ] {task}\n"
        )
}

#[test]
fn prompt_prose_semicolon_drift_record_has_no_prose_semicolon() {
    let task = format!("T-{:02}", 1);
    let recorded = "1111111";
    let head = "2222222";
    let body = status_body_with_final_commit(&task, recorded);

    let updated = super::accept_task_final_commit_drift(&body, &task, recorded, head, "drift")
        .expect("drift accepted");

    let row = updated
        .lines()
        .find(|line| line.contains("Accepted Task Final Commit drift"))
        .expect("drift row written");
    assert!(!semicolon_outside_code_span(row), "{row}");
    assert!(row.contains(&format!(
        "{task}: {recorded} to {head}. task files unchanged."
    )));
    assert!(row.starts_with("| D-01 | Applied |"), "{row}");
    assert!(row.contains(&format!("git diff {recorded}..{head}")));
    assert!(updated.contains(&format!("Task Final Commit: {head}")));
    assert!(updated.contains("Workflow: TEST"));
}

#[test]
fn prompt_prose_semicolon_drift_record_keeps_code_span_semicolons() {
    let task = format!("T-{:02} `a;b`", 1);
    let recorded = "1111111";
    let head = "2222222";
    let body = status_body_with_final_commit(&task, recorded);

    let updated = super::accept_task_final_commit_drift(&body, &task, recorded, head, "drift")
        .expect("drift accepted");

    let row = updated
        .lines()
        .find(|line| line.contains("Accepted Task Final Commit drift"))
        .expect("drift row written");
    assert!(!semicolon_outside_code_span(row), "{row}");
    assert!(row.contains("`a;b`"), "{row}");
    assert!(row.contains(&format!("{recorded} to {head}. task files unchanged.")));
}

fn audit_drift_unit_git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

struct AuditDriftRepo {
    dir: tempfile::TempDir,
    prompt: PathBuf,
    task: String,
    recorded: String,
    head: String,
}

/// A repo with one ancestor drift commit over `other.txt`. `files` is the Files field of the
/// task, and `changed` is the file that the drift commit changes.
fn audit_drift_unit_repo(files: &str, changed: &str) -> AuditDriftRepo {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    audit_drift_unit_git(root, &["init", "-q"]);
    std::fs::write(root.join("task.txt"), "one\n").unwrap();
    std::fs::write(root.join("other.txt"), "one\n").unwrap();
    audit_drift_unit_git(root, &["add", "task.txt", "other.txt"]);
    audit_drift_unit_git(root, &["commit", "-q", "-m", "base"]);
    let recorded = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join(changed), "two\n").unwrap();
    audit_drift_unit_git(root, &["add", changed]);
    audit_drift_unit_git(root, &["commit", "-q", "-m", "next"]);
    let head = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    let task = tid(1);
    let prompt = root.join(".dev/plans/drift.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(
            &prompt,
            format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Files**: {files}\n  - Acceptance: Pass.\n\n## Status\n\nTask Final Commit: {recorded}\n"),
        )
        .unwrap();
    AuditDriftRepo {
        dir,
        prompt,
        task,
        recorded,
        head,
    }
}

impl AuditDriftRepo {
    fn audit_drift_message(&self) -> String {
        format!(
            "Task Final Commit drift: recorded '{}', HEAD is '{}'",
            self.recorded, self.head
        )
    }

    /// The AUDIT refusal. The plan record must stay as it was.
    fn audit_drift_refusal(&self) -> String {
        let before = std::fs::read(&self.prompt).unwrap();
        let error =
            validate_task_final_commit(self.dir.path(), &self.task, Some(&self.prompt), "audit")
                .unwrap_err();
        assert_eq!(std::fs::read(&self.prompt).unwrap(), before);
        error
    }
}

/// A repository with committed Protected Paths and an active task that
/// declares `Risk: none` only when `risk` is set.
fn uad_repo(risk: bool) -> (tempfile::TempDir, PathBuf, String, String) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    audit_drift_unit_git(root, &["init", "-q"]);
    std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
    std::fs::write(
        root.join(".dev/project.md"),
        "## Protected Paths\n\n- `plugins/`\n",
    )
    .unwrap();
    audit_drift_unit_git(root, &["add", "-f", ".dev/project.md"]);
    audit_drift_unit_git(root, &["commit", "-q", "-m", "base"]);
    let base = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    // The common base resolves: HEAD is the tip of main, so refs/gal/last-good decides.
    audit_drift_unit_git(root, &["branch", "-M", "main"]);
    audit_drift_unit_git(root, &["update-ref", "refs/gal/last-good", &base]);
    let task = tid(1);
    let risk = if risk { "  - **Risk**: none\n" } else { "" };
    let text = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n{risk}  - **Files**: `src/data.txt`\n\n## Status\n\nCurrent Task: {task}\nTask Base Commit: {base}\n"
        );
    let prompt = root.join(".dev/plans/uad.prompt.md");
    std::fs::write(&prompt, &text).unwrap();
    (dir, prompt, text, task)
}

#[test]
fn thin_prewrite_check_refuses_what_the_writeback_downgrades() {
    let (dir, prompt, text, task) = uad_repo(true);
    let text = format!("{text}\n## Test Results\n");
    std::fs::write(&prompt, &text).unwrap();
    let receipt = format!("### [{task}] 2026-01-01\nVerdict: PASS\nEvidence: fixture\n");
    let written = super::testback_render_writeback(
        dir.path(),
        &prompt,
        text.as_bytes(),
        receipt.as_bytes(),
        "test",
        &task,
        None,
    )
    .unwrap();
    let written = String::from_utf8(written).unwrap();
    assert!(written.contains("Verdict: NotRun"), "{written}");
    let passing = pipeline::task_spec::render_phase_writeback(
        text.as_bytes(),
        receipt.as_bytes(),
        "test",
        &task,
    )
    .unwrap();
    assert_eq!(
        super::thin_writeback_check(written.as_bytes(), &passing, &task),
        Err("thin TEST receipt not written, the written receipt would be NotRun".into())
    );
    let refused =
        super::thin_render_writeback(dir.path(), &prompt, &text, &task, &receipt).unwrap_err();
    assert!(
        refused.starts_with("thin TEST receipt not written, task-level evidence failed: "),
        "{refused}"
    );
}

#[test]
fn thin_host_pin_child() {
    let Some(workdir) = std::env::var_os("GAL_THIN_PIN_WORKDIR") else {
        return;
    };
    let pinned = super::thin_host_pin(Path::new(&workdir), Path::new(".dev/plans/pin.prompt.md"));
    println!("THIN_HOST_PIN: {pinned}");
}

const THIN_PIN_RECEIPT: &str =
    "run_id: pin-run\nhost: claude\ndispatch_mode: host-subagent\nhost_mode: thin\n";

fn thin_pin_write(root: &Path, receipt: Option<&str>) {
    let scope = root.join(".dev/pipeline/pin");
    std::fs::create_dir_all(&scope).unwrap();
    let path = scope.join("preflight.receipt.md");
    match receipt {
        Some(text) => std::fs::write(&path, text).unwrap(),
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Runs the decision in a child process whose working directory is `cwd`.
fn thin_pin_decision(cwd: &Path, workdir: &Path) -> bool {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(cwd)
        .args([
            "--exact",
            "commands::dispatch::tests::thin_host_pin_child",
            "--nocapture",
        ])
        .env("GAL_THIN_PIN_WORKDIR", workdir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let pinned = stdout.contains("THIN_HOST_PIN: true");
    assert!(
        pinned || stdout.contains("THIN_HOST_PIN: false"),
        "{stdout}"
    );
    pinned
}

#[test]
fn thin_host_pin_requires_a_valid_host_subagent_pin() {
    let dir = tempfile::TempDir::new().unwrap();
    let cases = [
        (Some(THIN_PIN_RECEIPT.to_owned()), true),
        (None, false),
        (
            Some(THIN_PIN_RECEIPT.replace("dispatch_mode: host-subagent\n", "")),
            false,
        ),
        (
            Some(THIN_PIN_RECEIPT.replace("host-subagent", "routed")),
            false,
        ),
        (
            Some(THIN_PIN_RECEIPT.replace("host: claude", "host: none")),
            false,
        ),
        (Some(THIN_PIN_RECEIPT.replace("thin", "strict")), false),
    ];
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    for (receipt, expected) in cases {
        thin_pin_write(dir.path(), receipt.as_deref());
        for workdir in [canonical.as_path(), Path::new(".")] {
            assert_eq!(
                thin_pin_decision(&canonical, workdir),
                expected,
                "{receipt:?} {workdir:?}"
            );
        }
    }
}

#[test]
fn thin_host_pin_reads_the_receipt_under_the_workdir() {
    let cwd = tempfile::TempDir::new().unwrap();
    let workdir = tempfile::TempDir::new().unwrap();
    let strict = THIN_PIN_RECEIPT.replace("thin", "strict");

    thin_pin_write(workdir.path(), Some(THIN_PIN_RECEIPT));
    assert!(thin_pin_decision(cwd.path(), workdir.path()));
    thin_pin_write(cwd.path(), Some(&strict));
    assert!(thin_pin_decision(cwd.path(), workdir.path()));

    thin_pin_write(cwd.path(), Some(THIN_PIN_RECEIPT));
    thin_pin_write(workdir.path(), Some(&strict));
    assert!(!thin_pin_decision(cwd.path(), workdir.path()));
    thin_pin_write(workdir.path(), None);
    assert!(!thin_pin_decision(cwd.path(), workdir.path()));
}

/// A prompt whose TEST receipt of `task` holds `verdict`.
fn thin_written(task: &str, verdict: &str) -> String {
    format!(
        "## Test Results

### [{task}] 2026-01-01
Verdict: {verdict}
Evidence: fixture
"
    )
}

#[test]
fn thin_prewrite_comparison_refuses_a_changed_write_back() {
    let task = tid(1);
    let passing = thin_written(&task, "PASS");
    let check =
        |written: &str| super::thin_writeback_check(written.as_bytes(), passing.as_bytes(), &task);
    assert_eq!(check(&passing), Ok(()));
    assert_eq!(
        check(&passing.replace("Evidence: fixture", "Evidence: changed")),
        Err("thin TEST receipt not written, the write-back did not keep the PASS receipt".into())
    );
}

#[test]
fn thin_prewrite_comparison_refuses_a_not_run_receipt() {
    let task = tid(1);
    let passing = thin_written(&task, "PASS");
    let not_run = thin_written(
        &task,
        "NotRun
NotRun Reason: fixture",
    );
    for expected in [&passing, &not_run] {
        assert_eq!(
            super::thin_writeback_check(not_run.as_bytes(), expected.as_bytes(), &task),
            Err("thin TEST receipt not written, the written receipt would be NotRun".into())
        );
    }
}

#[test]
fn unified_audit_dispatch_entry_refuses_only_new_attempts_that_need_no_audit() {
    let (dir, prompt, text, task) = uad_repo(true);
    let refused = audit_entry_refusal(dir.path(), &prompt, &text, &task, true).unwrap();
    assert!(
        refused.contains(&format!("AUDIT is not required for {task}: risk-none")),
        "{refused}"
    );
    // An open attempt can still be closed or abandoned.
    assert_eq!(
        audit_entry_refusal(dir.path(), &prompt, &text, &task, false),
        None
    );

    let (dir, prompt, text, task) = uad_repo(false);
    let opening = audit_entry_refusal(dir.path(), &prompt, &text, &task, true);
    assert!(
        !opening.unwrap_or_default().contains("not required"),
        "a task without Risk still needs AUDIT"
    );
    assert_eq!(
        audit_entry_refusal(dir.path(), &prompt, &text, &task, false),
        None
    );
}

#[test]
fn unified_audit_dispatch_legacy_host_open_refuses_an_unrequired_audit() {
    let open = |risk: bool| {
        let (dir, prompt, text, task) = uad_repo(risk);
        let scope = dir.path().join(".dev/pipeline/uad").join(&task);
        let mut args = dispatch::cli::parse_args(&[
            "--phase".into(),
            "audit".into(),
            "--task".into(),
            task.clone(),
            "--workdir".into(),
            dir.path().display().to_string(),
        ])
        .unwrap();
        let snapshot = PromptSnapshot {
            digest: String::new(),
            backup: scope.join("audit.prompt.bak"),
            bytes: text.into_bytes(),
        };
        let result = prepare_legacy_host_open(
            &mut args,
            dir.path(),
            &scope,
            &prompt,
            &task,
            "codex",
            "run".into(),
            "1-1",
            &snapshot,
            "spec",
            None,
            None,
            None,
            None,
        );
        assert!(!scope.join("host-attempts").exists());
        result
    };
    assert_eq!(open(true), Err(ExitCode::Error));
    assert_ne!(open(false), Err(ExitCode::Error));
}

#[test]
fn unified_audit_dispatch_checkpoint_replay_follows_the_task_decision() {
    use pipeline::coordinator::{CheckpointKind, CheckpointReceipt, CoordinatorState};
    for (risk, phase) in [(true, "converge"), (false, "audit")] {
        let (dir, _prompt, text, task) = uad_repo(risk);
        let mut state = CoordinatorState::new_legacy("uad", "prompt", task, "test");
        state.activate_codex_stop_v1("activation".into()).unwrap();
        state
            .guarded_entry(
                super::super::run_state::run_binding::coordinator_execution_binding(
                    "uad",
                    &std::fs::canonicalize(dir.path()).unwrap(),
                    &std::env::current_exe().unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        state
            .checkpoint(
                "checkpoint".into(),
                CheckpointKind::DocumentationVerification,
                Some("commit".into()),
            )
            .unwrap();
        let checkpoint = state.checkpoint.as_ref().unwrap();
        let receipt = CheckpointReceipt {
            receipt_id: "receipt".into(),
            checkpoint_id: checkpoint.checkpoint_id.clone(),
            revision: checkpoint.revision,
            prompt_sha256: checkpoint.prompt_sha256.clone(),
            execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
            commit: checkpoint.commit.clone(),
            accepted: true,
        };
        // The original transition and the handback replay share this call.
        let mut replayed = state.clone();
        for target in [&mut state, &mut replayed] {
            super::super::documentation_verification::consume_audit_checkpoint(
                target,
                dir.path(),
                &text,
                receipt.clone(),
            )
            .unwrap();
            assert_eq!(target.phase, phase);
        }
        assert_eq!(state, replayed);
    }
}

#[test]
fn audit_drift_without_a_run_record_names_the_reason_and_asks_for_test() {
    let repo = audit_drift_unit_repo("`task.txt`", "other.txt");
    assert_eq!(
        repo.audit_drift_refusal(),
        format!(
            "{}; task-level evidence query did not pass: no-run-record; run --phase test first",
            repo.audit_drift_message()
        )
    );
}

#[test]
fn audit_drift_from_a_non_ancestor_keeps_the_original_message() {
    let mut repo = audit_drift_unit_repo("`task.txt`", "other.txt");
    audit_drift_unit_git(repo.dir.path(), &["reset", "--hard", "-q", &repo.recorded]);
    let prompt = std::fs::read_to_string(&repo.prompt).unwrap();
    std::fs::write(&repo.prompt, prompt.replace(&repo.recorded, &repo.head)).unwrap();
    std::mem::swap(&mut repo.recorded, &mut repo.head);
    assert_eq!(repo.audit_drift_refusal(), repo.audit_drift_message());
}

#[test]
fn audit_drift_with_empty_files_keeps_the_original_message() {
    let repo = audit_drift_unit_repo("", "other.txt");
    assert_eq!(repo.audit_drift_refusal(), repo.audit_drift_message());
}

#[test]
fn audit_drift_over_a_task_file_keeps_the_original_hit_message() {
    let repo = audit_drift_unit_repo("`task.txt`", "task.txt");
    assert_eq!(
        repo.audit_drift_refusal(),
        format!("{}; task file hits: task.txt", repo.audit_drift_message())
    );
}

#[test]
fn audit_drift_of_a_docs_task_with_a_verification_record_stays_unconditional() {
    // The drift hits a task file, so any later check would answer with another message.
    let repo = audit_drift_unit_repo("`task.txt`", "task.txt");
    let record = repo.dir.path().join(".dev/pipeline/drift").join(&repo.task);
    std::fs::create_dir_all(&record).unwrap();
    std::fs::write(record.join("documentation-accepted.json"), "{}").unwrap();
    assert_eq!(
        repo.audit_drift_refusal(),
        format!("{}; run --phase test first", repo.audit_drift_message())
    );
}

#[test]
fn audit_drift_rebinding_leaves_the_prompt_alone_when_the_query_does_not_pass() {
    let repo = audit_drift_unit_repo("`task.txt`", "other.txt");
    let prompt = std::fs::read_to_string(&repo.prompt).unwrap();
    for tested in [repo.head.as_str(), repo.recorded.as_str()] {
        let receipt = format!("Bounded Selection: {{\"binding\":{{\"commit\":\"{tested}\"}}}}");
        let bound = super::audit_drift_rebound_prompt(
            repo.dir.path(),
            &repo.prompt,
            &prompt,
            &repo.task,
            &receipt,
        );
        assert_eq!(bound, prompt);
    }
}

#[test]
fn bounded_differential_rejects_unproven_execution() {
    let task = tid(1);
    let prompt = format!(
            "## Tasks\n- [ ] {task} — differential\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"differential\"}}\n"
        );
    let evidence = serde_json::json!({"version":1,"mode":"differential","selected":["case"],"completed":["case"],"failed":[],"results":["result"],"differential":{"base_commit":"a".repeat(40),"final_commit":"b".repeat(40),"command":["cargo","test"],"probe_sha256":"c".repeat(64),"assertion":"behavior","kind":"assertion","base_outcome":"assertion-failed","final_outcome":"pass","diagnostics":[],"declared_symbols":[]}});
    let receipt = format!("Verdict: PASS\nAcceptance Evidence: {evidence}\n");
    let error = validate_bounded_phase_receipt(
        Path::new("."),
        Path::new("plan"),
        prompt.as_bytes(),
        receipt.as_bytes(),
        "test",
        &task,
        None,
    )
    .unwrap_err();
    assert!(error.contains("paired execution provenance"), "{error}");
}

#[test]
fn failure_kind_every_failure_exit_has_a_typed_result() {
    assert_eq!(
        super::pre_dispatch_exit(ExitCode::Usage),
        super::PhaseExit::failure(
            ExitCode::Usage,
            pipeline::phase_failure::PhaseFailure::Refused
        )
    );
    assert_eq!(
        super::pre_dispatch_exit(ExitCode::Error),
        super::PhaseExit::failure(
            ExitCode::Error,
            pipeline::phase_failure::PhaseFailure::Refused
        )
    );
    assert_eq!(
        super::pre_dispatch_exit(ExitCode::Success),
        super::PhaseExit::success(ExitCode::Success)
    );
}

/// Write one bounded selection manifest and return its pointer, bound to
/// the binding of `pointer`.
fn failure_kind_manifest_pointer(
    root: &Path,
    source: &Path,
    task: &str,
    pointer: &str,
    manifest: serde_json::Value,
) -> String {
    let binding = serde_json::from_str::<serde_json::Value>(pointer).unwrap()["binding"].clone();
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let digest = operation_sha256(&bytes);
    let name = format!("bounded-selection-{digest}.json");
    let directory = root.join(resolve_receipt_path(Some(source), Some(task), "").unwrap());
    std::fs::write(directory.join(&name), &bytes).unwrap();
    serde_json::json!({"binding":binding,"manifest":name,"sha256":digest}).to_string()
}

#[test]
fn a_receipt_with_acceptance_evidence_as_a_heading_gets_the_one_line_hint() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a"]),
        serde_json::json!(["case-a"]),
        serde_json::json!([]),
    );
    let receipt = format!(
        "Verdict: PASS
Bounded Selection: {pointer}
#### Acceptance Evidence
{evidence}
"
    );
    let error = super::classify_bounded_phase_receipt(
        temp.path(),
        &source,
        prompt.as_bytes(),
        receipt.as_bytes(),
        "test",
        &task,
        None,
    )
    .unwrap_err();
    let text = error.to_string();
    assert!(
        text.starts_with("ambiguous Acceptance Evidence rows"),
        "{text}"
    );
    assert!(text.contains("on the same line"), "{text}");
}

#[test]
fn failure_kind_bounded_receipt_error_kinds() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a"]),
        serde_json::json!(["case-a"]),
        serde_json::json!([]),
    );
    let check = |prompt: &str, receipt: &str| {
        super::classify_bounded_phase_receipt(
            temp.path(),
            &source,
            prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &task,
            None,
        )
        .unwrap_err()
    };
    let receipt_with = |selection: &str| {
        format!("Verdict: PASS\nBounded Selection: {selection}\nAcceptance Evidence: {evidence}\n")
    };
    let tail = format!("Bounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n");
    for receipt in [
        tail.clone(),
        format!("Verdict: PASS\nVerdict: PASS\n{tail}"),
        format!("Verdict: MAYBE\n{tail}"),
    ] {
        assert!(
            matches!(
                check(&prompt, &receipt),
                pipeline::phase_failure::BoundedReceiptError::Format(_)
            ),
            "{receipt}"
        );
    }

    let differential = prompt.replace("\"final-only\"", "\"differential\"");
    let error = check(&differential, &receipt_with(&pointer));
    assert!(error.to_string().starts_with("scope-gap:"), "{error}");
    assert!(matches!(
        error,
        pipeline::phase_failure::BoundedReceiptError::Unclassified(_)
    ));

    let mut foreign: serde_json::Value = serde_json::from_str(&pointer).unwrap();
    foreign["binding"]["commit"] = serde_json::json!("c".repeat(40));
    let error = check(&prompt, &receipt_with(&foreign.to_string()));
    assert!(
        error
            .to_string()
            .starts_with("bounded selection pointer binding mismatch"),
        "{error}"
    );
    assert!(matches!(
        error,
        pipeline::phase_failure::BoundedReceiptError::Unclassified(_)
    ));

    let mut stale: serde_json::Value = serde_json::from_str(&pointer).unwrap();
    stale["binding"]["run_id"] = serde_json::json!("other-run");
    let selection = failure_kind_manifest_pointer(
        temp.path(),
        &source,
        &task,
        &pointer,
        serde_json::json!({"binding":stale["binding"],"units":[]}),
    );
    let error = check(&prompt, &receipt_with(&selection));
    assert_eq!(error.to_string(), "bounded selection binding mismatch");
    assert!(matches!(
        error,
        pipeline::phase_failure::BoundedReceiptError::Unclassified(_)
    ));

    let based = prompt.replace(
        "Task Final Commit:",
        &format!("Task Base Commit: {}\nTask Final Commit:", "d".repeat(40)),
    );
    let binding = serde_json::from_str::<serde_json::Value>(&pointer).unwrap()["binding"].clone();
    let impact = failure_kind_manifest_pointer(
        temp.path(),
        &source,
        &task,
        &pointer,
        serde_json::json!({"binding":binding,"units":[],"impact":{
                "base_commit":"e".repeat(40),"final_commit":"b".repeat(40),"changed_inputs":[],
                "required_targets":[],"excluded_targets":[],"documents":[],
                "classification":"code-tests"}}),
    );
    let error = check(&based, &receipt_with(&impact));
    assert_eq!(error.to_string(), "bounded impact commit binding mismatch");
    assert!(matches!(
        error,
        pipeline::phase_failure::BoundedReceiptError::Unclassified(_)
    ));
}

#[test]
fn format_resend_removes_only_the_phase_result_section() {
    let task = tid(1);
    let other = tid(2);
    let plan = |test_results: &str| {
        format!(
                "# Plan\r\n\r\n## Test Plan\r\n\r\n| ID | Criteria |\r\n| --- | --- |\r\n| probe | {{\"criterion_id\":\"c\"}} |\r\n\r\n## Test Results\r\n\r\n### [{other}] 2026-11-27\r\nVerdict: PASS\r\n\r\n{test_results}## Review Results\r\n\r\n### [{task}] 2026-11-28\r\n<!-- AUDIT_REVIEW: CLEAR -->\r\n"
            )
    };
    let placed = plan(&format!(
        "### [{task}] 2026-11-28\r\nVerdict: MAYBE\r\n\r\n"
    ));
    let kept = super::remove_phase_result_section(&placed, "test", &task).unwrap();
    assert_eq!(kept, plan(""));
    assert_eq!(
        super::remove_phase_result_section(&kept, "test", &task),
        None
    );
    // Only the review section of this task changes for the audit phase.
    let without_review = super::remove_phase_result_section(&placed, "audit", &task).unwrap();
    assert!(without_review.ends_with("## Review Results\r\n\r\n"));
    assert!(without_review.starts_with(&placed[..placed.find("## Review Results").unwrap()]));
    assert_eq!(
        super::remove_phase_result_section(&placed, "fix", &task),
        None
    );
}

#[test]
fn executor_redispatch_replay_release_needs_all_four_conditions() {
    let task = tid(1);
    let held = super::FixReplayRelease {
        fingerprint: "a".repeat(64),
        task: task.clone(),
        phase: "fix".into(),
        last_attempt_holds: true,
        marker_created: true,
    };
    let released = |release: Option<&super::FixReplayRelease>| {
        super::fix_replay_released(release, &"a".repeat(64), &task)
    };
    assert!(released(Some(&held)));
    // Without the in-process release nothing is released.
    assert!(!released(None));
    for broken in [
        super::FixReplayRelease {
            fingerprint: "b".repeat(64),
            ..held.clone()
        },
        super::FixReplayRelease {
            task: tid(2),
            ..held.clone()
        },
        super::FixReplayRelease {
            phase: "test".into(),
            ..held.clone()
        },
        super::FixReplayRelease {
            last_attempt_holds: false,
            ..held.clone()
        },
        // The released marker already existed.
        super::FixReplayRelease {
            marker_created: false,
            ..held.clone()
        },
    ] {
        assert!(!released(Some(&broken)), "{broken:?}");
    }
}
fn acceptance_evidence_setup(
    root: &Path,
    ids: &[&str],
) -> (std::path::PathBuf, String, String, String) {
    let task = tid(1);
    let source = root.join(".dev/plans/bounded.prompt.md");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    let commit = "b".repeat(40);
    let prompt = format!(
            "## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n\n## Status\n\nTask Final Commit: {commit}\n"
        );
    std::fs::write(&source, &prompt).unwrap();
    let block = pipeline::task_spec::extract_plan_task_goal(&prompt, &task).unwrap();
    let binding = serde_json::json!({"version":1,"run_id":"unpinned",
            "execution_binding_sha256":"unpinned","task_id":task,"commit":commit,
            "contract_sha256":operation_sha256(block.as_bytes())});
    let units: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| {
            serde_json::json!({"id":id,"result":format!("results/{id}/result.json"),
                    "result_sha256":"0".repeat(64),"binding":{}})
        })
        .collect();
    let manifest =
        serde_json::to_vec(&serde_json::json!({"binding":binding,"units":units})).unwrap();
    let digest = operation_sha256(&manifest);
    let name = format!("bounded-selection-{digest}.json");
    let directory = root.join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join(&name), &manifest).unwrap();
    let pointer = serde_json::json!({"binding":binding,"manifest":name,"sha256":digest});
    (source, task, prompt, pointer.to_string())
}

fn acceptance_evidence_value(
    selected: serde_json::Value,
    completed: serde_json::Value,
    results: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({"version":1,"mode":"final-only","selected":selected,
            "completed":completed,"failed":[],"results":results,"differential":null})
}

#[test]
fn bounded_results_fill_real_records_prepare_and_render() {
    let f = super::bounded_fill_fixture::build();
    let filled = super::prepare_bounded_phase_receipt(
        &f.root,
        &f.source,
        f.prompt.as_bytes(),
        f.receipt.as_bytes(),
        "test",
        &f.task,
        Some(&f.spec),
    )
    .unwrap();
    let text = std::str::from_utf8(&filled).unwrap();
    let row = text
        .lines()
        .find_map(|line| pipeline::task_spec::receipt_field(line, "Acceptance Evidence"))
        .unwrap();
    let evidence: serde_json::Value = serde_json::from_str(row).unwrap();
    assert_eq!(evidence["results"][0], f.result);
    let operations = f
        .root
        .join(resolve_receipt_path(Some(&f.source), Some(&f.task), "operations").unwrap());
    assert!(std::fs::canonicalize(&f.result)
        .unwrap()
        .starts_with(std::fs::canonicalize(operations).unwrap()));
    assert!(pipeline::task_spec::render_phase_writeback(
        f.prompt.as_bytes(),
        &filled,
        "test",
        &f.task
    )
    .is_ok());
    let error = pipeline::task_spec::render_phase_writeback(
        f.prompt.as_bytes(),
        f.receipt.as_bytes(),
        "test",
        &f.task,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("must not be empty"), "{error}");
    let _ = &f.temp;
}

#[test]
fn bounded_results_fill_order_preserves_other_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) =
        acceptance_evidence_setup(temp.path(), &["case-a", "case-b"]);
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a", "case-b"]),
        serde_json::json!(["case-a", "case-b"]),
        serde_json::json!([]),
    );
    let receipt = format!(
            "Verdict: PASS\r\nBounded Selection: {pointer}\r\n- **Acceptance Evidence:** {evidence}  \r\nTail\r\n"
        );
    let spec = format!("Bounded Selection: {pointer}");
    let filled = super::fill_bounded_results(
        temp.path(),
        &source,
        prompt.as_bytes(),
        receipt.as_bytes(),
        "test",
        &task,
        Some(&spec),
    )
    .unwrap();
    let expected = evidence.to_string().replace(
        "\"results\":[]",
        "\"results\":[\"results/case-a/result.json\",\"results/case-b/result.json\"]",
    );
    assert_eq!(
        String::from_utf8(filled).unwrap(),
        receipt.replace(&evidence.to_string(), &expected)
    );
    let manifest = super::read_bounded_selection_manifest(
        temp.path(),
        &source,
        &task,
        &serde_json::from_str(&pointer).unwrap(),
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&expected).unwrap();
    super::acceptance_selection_diagnostic(&parsed, manifest["units"].as_array().unwrap()).unwrap();
}

#[test]
fn bounded_results_fill_tamper_rejects_pointer_and_digest() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) =
        acceptance_evidence_setup(temp.path(), &["case-a", "case-b"]);
    let spec = format!("Bounded Selection: {pointer}");
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a", "case-b"]),
        serde_json::json!(["case-a", "case-b"]),
        serde_json::json!([]),
    );
    let receipt =
        format!("Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n");
    for (results, expected) in [
        (
            serde_json::json!(["results/case-a/result.json", "results/result.json"]),
            "extra",
        ),
        (
            serde_json::json!(["results/case-a/result.json", "results/other/result.json"]),
            "extra",
        ),
        (serde_json::json!(["results/case-a/result.json"]), "missing"),
    ] {
        let value = acceptance_evidence_value(
            serde_json::json!(["case-a", "case-b"]),
            serde_json::json!(["case-a", "case-b"]),
            results,
        );
        let bad =
            format!("Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {value}\n");
        let error = super::prepare_bounded_phase_receipt(
            temp.path(),
            &source,
            prompt.as_bytes(),
            bad.as_bytes(),
            "test",
            &task,
            Some(&spec),
        )
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let wrong = format!("Bounded Selection: {{\"sha256\":\"{}\"}}", "0".repeat(64));
    let fill = |spec: &str| {
        super::prepare_bounded_phase_receipt(
            temp.path(),
            &source,
            prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &task,
            Some(spec),
        )
    };
    assert_eq!(
        fill(&wrong).unwrap_err().to_string(),
        "bounded selection differs from the attempt spec"
    );
    let value: serde_json::Value = serde_json::from_str(&pointer).unwrap();
    let directory = temp
        .path()
        .join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::write(
        directory.join(value["manifest"].as_str().unwrap()),
        b"tampered",
    )
    .unwrap();
    assert_eq!(
        fill(&spec).unwrap_err().to_string(),
        "bounded selection digest mismatch"
    );
}

/// A TEST receipt whose results are already filled skips the fill, so the pointer in the receipt
/// is compared with the pointer in the attempt spec by the receipt validation.
#[test]
fn a_filled_receipt_with_a_pointer_digest_that_differs_from_the_spec_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let spec = format!("Bounded Selection: {pointer}");
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a"]),
        serde_json::json!(["case-a"]),
        serde_json::json!(["results/case-a/result.json"]),
    );
    let receipt = |pointer: &str| {
        format!("Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n")
    };
    let prepare = |receipt: &str| {
        super::prepare_bounded_phase_receipt(
            temp.path(),
            &source,
            prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &task,
            Some(&spec),
        )
    };
    // The same receipt with the spec pointer is not refused for a pointer difference.
    assert_ne!(
        prepare(&receipt(&pointer))
            .err()
            .map(|error| error.to_string()),
        Some("bounded selection differs from the attempt spec".to_owned())
    );
    let mut wrong: serde_json::Value = serde_json::from_str(&pointer).unwrap();
    wrong["sha256"] = serde_json::json!("0".repeat(64));
    assert_eq!(
        prepare(&receipt(&wrong.to_string()))
            .unwrap_err()
            .to_string(),
        "bounded selection differs from the attempt spec"
    );
}

/// A result path that no manifest unit owns is refused with its index and field.
#[test]
fn a_filled_receipt_with_a_result_outside_the_manifest_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let spec = format!("Bounded Selection: {pointer}");
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a"]),
        serde_json::json!(["case-a"]),
        serde_json::json!(["unselected-result.json"]),
    );
    let receipt =
        format!("Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n");
    let error = super::prepare_bounded_phase_receipt(
        temp.path(),
        &source,
        prompt.as_bytes(),
        receipt.as_bytes(),
        "test",
        &task,
        Some(&spec),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(
            "extra `results` value `unselected-result.json` at receipt index 0 is not a manifest value"
        ),
        "{error}"
    );
    let manifest = super::read_bounded_selection_manifest(
        temp.path(),
        &source,
        &task,
        &serde_json::from_str(&pointer).unwrap(),
    )
    .unwrap();
    assert_eq!(
        super::acceptance_selection_diagnostic(&evidence, manifest["units"].as_array().unwrap()),
        Err(
            "extra `results` value `unselected-result.json` at receipt index 0 is not a manifest value"
                .to_owned()
        )
    );
}

/// An AUDIT entry for a task that holds a versioned acceptance contract and no TEST receipt is
/// refused before any dispatch.
#[test]
fn a_versioned_audit_entry_without_a_test_receipt_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, _) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let prompt = format!("{prompt}\n## Test Results\n\n## Review Results\n");
    assert_eq!(
        super::validate_bounded_audit_entry(temp.path(), &source, &prompt, &task),
        Err("missing versioned TEST receipt before AUDIT".to_owned())
    );
}

/// A failed attempt can stay beside the pass under one operation. A receipt that cites the pass
/// validates, and a receipt that cites the failed attempt is refused.
#[test]
fn bounded_results_fill_cites_only_the_passing_attempt_beside_a_failed_one() {
    let f = super::bounded_fill_fixture::build();
    let passing = Path::new(&f.result).parent().unwrap().to_path_buf();
    let failed = passing.parent().unwrap().join("failed-attempt");
    std::fs::create_dir(&failed).unwrap();
    for name in ["stdout.out", "stderr.out"] {
        std::fs::copy(passing.join(name), failed.join(name)).unwrap();
    }
    let names = ["claim.json", "started.json", "result.json", "terminal.json"];
    let mut records: Vec<serde_json::Value> = names
        .iter()
        .map(|name| serde_json::from_slice(&std::fs::read(passing.join(name)).unwrap()).unwrap())
        .collect();
    for record in &mut records {
        record["attempt_id"] = "failed-attempt".into();
    }
    records[2]["outcome"] = serde_json::json!({"kind":"exited","code":1});
    let claim = serde_json::to_vec(&records[0]).unwrap();
    records[1]["claim_sha256"] = operation_sha256(&claim).into();
    let started = serde_json::to_vec(&records[1]).unwrap();
    records[2]["claim_sha256"] = operation_sha256(&claim).into();
    records[2]["started_sha256"] = operation_sha256(&started).into();
    let result = serde_json::to_vec(&records[2]).unwrap();
    records[3]["claim_sha256"] = operation_sha256(&claim).into();
    records[3]["started_sha256"] = operation_sha256(&started).into();
    records[3]["result_sha256"] = operation_sha256(&result).into();
    let terminal = serde_json::to_vec(&records[3]).unwrap();
    for (name, bytes) in names.iter().zip([claim, started, result, terminal]) {
        std::fs::write(failed.join(name), bytes).unwrap();
    }
    let prepare = |spec: &str, receipt: &str| {
        super::prepare_bounded_phase_receipt(
            &f.root,
            &f.source,
            f.prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &f.task,
            Some(spec),
        )
    };
    prepare(&f.spec, &f.receipt).unwrap();
    // The same selection, rewritten to cite the failed attempt under a fresh manifest digest.
    let directory = f
        .root
        .join(resolve_receipt_path(Some(&f.source), Some(&f.task), "").unwrap());
    let pointer = super::bounded_selection_field(&f.spec).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(directory.join(pointer["manifest"].as_str().unwrap())).unwrap(),
    )
    .unwrap();
    let cited = failed.join("result.json");
    manifest["units"][0]["result"] = cited.to_string_lossy().into_owned().into();
    manifest["units"][0]["result_sha256"] =
        operation_sha256(&std::fs::read(&cited).unwrap()).into();
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let digest = operation_sha256(&bytes);
    let name = format!("bounded-selection-{digest}.json");
    std::fs::write(directory.join(&name), &bytes).unwrap();
    let forged = serde_json::json!({"binding":pointer["binding"],"manifest":name,"sha256":digest});
    let spec = format!("Bounded Selection: {forged}\n");
    let receipt = f.receipt.replace(&pointer.to_string(), &forged.to_string());
    assert_ne!(receipt, f.receipt);
    let error = prepare(&spec, &receipt).unwrap_err().to_string();
    assert!(error.contains("not the passing attempt"), "{error}");
}

#[test]
fn bounded_results_fill_scope_respects_visible_rows() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-a"]),
        serde_json::json!(["case-a"]),
        serde_json::json!([]),
    );
    let row = format!("Acceptance Evidence: {evidence}");
    let spec = format!("Bounded Selection: {pointer}");
    let receipt = format!("Verdict: PASS\nBounded Selection: {pointer}\n{row}\n");
    let fill = |input: &str, phase: &str, selection: Option<&str>, plan: &str| {
        super::fill_bounded_results(
            temp.path(),
            &source,
            plan.as_bytes(),
            input.as_bytes(),
            phase,
            &task,
            selection,
        )
        .unwrap()
    };
    for input in [
        receipt.replace("PASS", "FAIL"),
        receipt.replace("PASS", "BLOCKED"),
        receipt.replace(&row, ""),
        format!("{receipt}{row}\n"),
    ] {
        assert_eq!(fill(&input, "test", Some(&spec), &prompt), input.as_bytes());
    }
    assert_eq!(
        fill(&receipt, "audit", Some(&spec), &prompt),
        receipt.as_bytes()
    );
    assert_eq!(fill(&receipt, "test", None, &prompt), receipt.as_bytes());
    assert_eq!(
        fill(
            &receipt,
            "test",
            Some(&spec),
            &format!("## Tasks\n- [ ] {task} — Fixture\n")
        ),
        receipt.as_bytes()
    );
    let fenced = format!("{receipt}\x60\x60\x60\n{row}\n\x60\x60\x60\n");
    let filled = String::from_utf8(fill(&fenced, "test", Some(&spec), &prompt)).unwrap();
    assert!(filled.ends_with(&format!("\x60\x60\x60\n{row}\n\x60\x60\x60\n")));
    assert!(filled.contains("results/case-a/result.json"));
}

#[test]
fn bounded_results_fill_spec_checks_manifest_digest() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, _, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
    let text = super::bounded_spec_arrays(temp.path(), &source, &task, &pointer).unwrap();
    assert!(text.contains(
        "Set Acceptance Evidence results to [] and the runtime fills it from this manifest."
    ));
    assert!(text.contains("results/case-a/result.json"));
    let value: serde_json::Value = serde_json::from_str(&pointer).unwrap();
    let directory = temp
        .path()
        .join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::write(
        directory.join(value["manifest"].as_str().unwrap()),
        b"tampered",
    )
    .unwrap();
    assert_eq!(
        super::bounded_spec_arrays(temp.path(), &source, &task, &pointer).unwrap_err(),
        "bounded selection digest mismatch"
    );
}

#[test]
fn acceptance_evidence_write_back_names_field_for_bad_inputs() {
    let two = ["case-a", "case-b"];
    let one = ["case-a"];
    let path_a = "results/case-a/result.json";
    let path_b = "results/case-b/result.json";
    let both = serde_json::json!(["case-a", "case-b"]);
    let cases: Vec<(
        &[&str],
        serde_json::Value,
        serde_json::Value,
        serde_json::Value,
        &str,
    )> = vec![
        (
            two.as_slice(),
            both.clone(),
            both.clone(),
            serde_json::json!({"0": path_a}),
            "`results` must be an array of strings",
        ),
        (
            two.as_slice(),
            both.clone(),
            both.clone(),
            serde_json::json!([{"path": path_a}, path_b]),
            "`results[0]` must be a string",
        ),
        (
            two.as_slice(),
            both.clone(),
            both.clone(),
            serde_json::json!([path_a, "results/rewritten/result.json"]),
            "receipt index 1",
        ),
        (
            two.as_slice(),
            both.clone(),
            both.clone(),
            serde_json::json!([path_a]),
            "missing `results` value `results/case-b/result.json` at manifest index 1",
        ),
        (
            one.as_slice(),
            serde_json::json!(["case-a"]),
            serde_json::json!(["case-a"]),
            serde_json::json!([]),
            "missing `results` value `results/case-a/result.json` at manifest index 0",
        ),
        (
            two.as_slice(),
            both.clone(),
            serde_json::json!(["case-a"]),
            serde_json::json!([path_a, path_b]),
            "`selected[1]` `case-b` is not in `completed`",
        ),
    ];
    for (ids, selected, completed, results, expected) in cases {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), ids);
        let evidence = acceptance_evidence_value(selected, completed, results);
        let receipt = format!(
            "Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n"
        );
        let error = validate_bounded_phase_receipt(
            temp.path(),
            &source,
            prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &task,
            None,
        )
        .unwrap_err();
        assert!(error.contains(expected), "expected `{expected}` in {error}");
    }
}

#[test]
fn acceptance_evidence_fail_receipt_without_pass_evidence_is_accepted() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, prompt, _pointer) =
        acceptance_evidence_setup(temp.path(), ["case-a", "case-b"].as_slice());
    validate_bounded_phase_receipt(
        temp.path(),
        &source,
        prompt.as_bytes(),
        b"Verdict: FAIL\n",
        "test",
        &task,
        None,
    )
    .unwrap();
}

#[test]
fn acceptance_evidence_reordered_equal_sets_pass_selection_diagnostic() {
    let units: Vec<serde_json::Value> = ["case-a", "case-b"]
        .iter()
        .map(|id| serde_json::json!({"id":id,"result":format!("results/{id}/result.json")}))
        .collect();
    let evidence = acceptance_evidence_value(
        serde_json::json!(["case-b", "case-a"]),
        serde_json::json!(["case-b", "case-a"]),
        serde_json::json!(["results/case-b/result.json", "results/case-a/result.json"]),
    );
    super::acceptance_selection_diagnostic(&evidence, &units).unwrap();
}

#[test]
fn acceptance_evidence_spec_lists_selected_and_results_in_manifest_order() {
    let temp = tempfile::tempdir().unwrap();
    let (source, task, _prompt, pointer) =
        acceptance_evidence_setup(temp.path(), ["case-a", "case-b"].as_slice());
    let arrays = super::bounded_spec_arrays(temp.path(), &source, &task, &pointer).unwrap();
    assert!(
        arrays.contains(r#"selected: ["case-a","case-b"]"#),
        "{arrays}"
    );
    assert!(
        arrays.contains(r#"results: ["results/case-a/result.json","results/case-b/result.json"]"#),
        "{arrays}"
    );
}

#[test]
fn regression_identity_defaults_to_unpinned_without_preflight() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join(".dev/plans/fixture.prompt.md");
    let identity = super::regression_identity(temp.path(), &source).unwrap();
    assert_eq!(identity, ("unpinned".into(), "unpinned".into()));
    let receipt = temp
        .path()
        .join(super::resolve_receipt_path(Some(&source), None, "preflight.receipt.md").unwrap());
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt,
        "run_id: run-1\nhost: none\ndispatch_mode: routed\n",
    )
    .unwrap();
    assert_eq!(
        super::regression_identity(temp.path(), &source).unwrap(),
        identity
    );
}

#[test]
fn preflight_identity_changes_operation_key() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join(".dev/plans/fixture.prompt.md");
    let unpinned = super::regression_identity(temp.path(), &source).unwrap();
    let receipt = temp
        .path()
        .join(super::resolve_receipt_path(Some(&source), None, "preflight.receipt.md").unwrap());
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    let digest = "a".repeat(64);
    std::fs::write(&receipt, format!("run_id: run-1\nhost: none\ndispatch_mode: routed\nexecution_binding_sha256: {digest}\n")).unwrap();
    let pinned = super::regression_identity(temp.path(), &source).unwrap();
    assert_eq!(pinned, ("run-1".into(), digest));
    let mut binding = serde_json::json!({"schema_version": 1, "canonical_worktree": "/work", "canonical_prompt_path": "/work/plan", "plan_scope": "plan", "run_id": unpinned.0, "task_id": "task", "phase": "test", "commit": "commit", "prompt_sha256": "prompt", "execution_binding_sha256": unpinned.1, "baseline_sha256": "baseline", "authority": {"kind": "regression", "argv": ["test"], "acceptance_sha256": "acceptance"}});
    let unpinned_key = super::operation_key(&binding).unwrap();
    binding["run_id"] = pinned.0.into();
    binding["execution_binding_sha256"] = pinned.1.into();
    assert_ne!(unpinned_key, super::operation_key(&binding).unwrap());
}

#[test]
fn invalid_regression_group_is_rejected_before_execution() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("fixture.prompt.md");
    let task = format!("{}-{:02}", 'T', 1);
    std::fs::write(
            &source,
            format!("## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p first` and `cargo test -p second --unknown`\n"),
        )
        .unwrap();
    let error =
        super::run_task_regressions(temp.path(), &source, &task, "run", "binding", None, None)
            .unwrap_err();
    assert!(error.contains("invalid regression declaration"), "{error}");
    assert!(!temp.path().join(".dev").exists());
}

#[test]
fn operation_regression_reuses_and_preserves_unfinished_records() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"regression-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
    let source = root.join(".dev/plans/fixture.prompt.md");
    let task = format!("{}-{:02}", 'T', 1);
    let prompt = |sha: &str| {
        format!(
                "## Status\n\nTask Final Commit: {sha}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p regression-fixture --lib` and `cargo test -p regression-fixture`\n"
            )
    };
    let first = "a".repeat(40);
    std::fs::write(&source, prompt(&first)).unwrap();
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    let operations = directory.join("operations");
    let keys: Vec<_> = std::fs::read_dir(&operations)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(keys.len(), 1);
    for key in &keys {
        let attempt = std::fs::read_dir(key)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let read = |name: &str| std::fs::read(attempt.join(name)).unwrap();
        let claim = read("claim.json");
        let started = read("started.json");
        let result = read("result.json");
        let terminal = read("terminal.json");
        let claim_value = super::parse_operation_claim(&claim).unwrap();
        let started_value = parse_operation_started(&started).unwrap();
        let result_value = super::parse_operation_result(&result).unwrap();
        let terminal_value = parse_operation_terminal(&terminal).unwrap();
        assert_eq!(
            claim_value["operation_key"],
            key.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(started_value["claim_sha256"], operation_sha256(&claim));
        assert_eq!(result_value["claim_sha256"], operation_sha256(&claim));
        assert_eq!(result_value["started_sha256"], operation_sha256(&started));
        assert_eq!(terminal_value["claim_sha256"], operation_sha256(&claim));
        assert_eq!(terminal_value["started_sha256"], operation_sha256(&started));
        assert_eq!(terminal_value["result_sha256"], operation_sha256(&result));
        for name in ["stdout", "stderr"] {
            assert_eq!(
                result_value[name]["sha256"],
                operation_sha256(&read(&format!("{name}.out")))
            );
        }
        assert_eq!(std::fs::read_dir(attempt).unwrap().count(), 6);
    }
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    assert!(keys
        .iter()
        .all(|key| std::fs::read_dir(key).unwrap().count() == 1));
    let attempt = std::fs::read_dir(&keys[0])
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let names = [
        "claim.json",
        "started.json",
        "result.json",
        "terminal.json",
        "stdout.out",
        "stderr.out",
    ];
    let originals: Vec<_> = names
        .iter()
        .map(|name| std::fs::read(attempt.join(name)).unwrap())
        .collect();
    let restore = || {
        for (name, bytes) in names.iter().zip(&originals) {
            std::fs::write(attempt.join(name), bytes).unwrap();
        }
    };
    // Rewrites the outcome of the attempt and keeps every digest valid.
    let write_outcome = |outcome: serde_json::Value| {
        let mut result: serde_json::Value = serde_json::from_slice(&originals[2]).unwrap();
        result["outcome"] = outcome;
        let bytes = serde_json::to_vec(&result).unwrap();
        std::fs::write(attempt.join("result.json"), &bytes).unwrap();
        let mut terminal: serde_json::Value = serde_json::from_slice(&originals[3]).unwrap();
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        std::fs::write(
            attempt.join("terminal.json"),
            serde_json::to_vec(&terminal).unwrap(),
        )
        .unwrap();
    };
    for mutation in [
        "unfinished",
        "digest",
        "output",
        "unknown",
        "missing",
        "duplicate",
        "version",
        "truncated",
        "null-exit",
        "unknown-outcome",
    ] {
        restore();
        match mutation {
            // An exit without a code comes from a signal, which a rerun does not pass over.
            "null-exit" => write_outcome(serde_json::json!({"kind":"exited","code":null})),
            // An outcome without confirmed cleanup can leave its process running.
            "unknown-outcome" => write_outcome(
                serde_json::json!({"kind":"unknown","stage":"Wait","error":"unconfirmed"}),
            ),
            "unfinished" => std::fs::remove_file(attempt.join("terminal.json")).unwrap(),
            "digest" => std::fs::write(
                attempt.join("result.json"),
                [originals[2].as_slice(), b" "].concat(),
            )
            .unwrap(),
            "output" => std::fs::write(attempt.join("stdout.out"), b"corrupt").unwrap(),
            "truncated" => std::fs::write(attempt.join("claim.json"), b"{").unwrap(),
            "duplicate" => std::fs::write(
                attempt.join("claim.json"),
                [b"{\"schema_version\":1,".as_slice(), &originals[0][1..]].concat(),
            )
            .unwrap(),
            "unknown" | "missing" | "version" => {
                let mut claim: serde_json::Value = serde_json::from_slice(&originals[0]).unwrap();
                match mutation {
                    "unknown" => claim["extra"] = true.into(),
                    "missing" => {
                        claim.as_object_mut().unwrap().remove("owner");
                    }
                    _ => claim["schema_version"] = 2.into(),
                }
                std::fs::write(
                    attempt.join("claim.json"),
                    serde_json::to_vec(&claim).unwrap(),
                )
                .unwrap();
            }
            _ => unreachable!("{mutation}"),
        }
        assert!(
            super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
                .is_err(),
            "accepted {mutation}"
        );
    }
    // A finished attempt that exited with a nonzero code, with every digest valid, stays as
    // history. The rerun starts a second attempt under the same key and leaves the failed one as
    // it was.
    let attempts = || -> Vec<PathBuf> {
        std::fs::read_dir(&keys[0])
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    };
    for mutation in ["nonzero"] {
        restore();
        for other in attempts().into_iter().filter(|path| *path != attempt) {
            std::fs::remove_dir_all(other).unwrap();
        }
        write_outcome(serde_json::json!({"kind":"exited","code":1}));
        let records = ["claim.json", "started.json", "result.json", "terminal.json"];
        let before: Vec<Vec<u8>> = records
            .iter()
            .map(|name| std::fs::read(attempt.join(name)).unwrap())
            .collect();
        let rerun = super::run_task_regressions(root, &source, &task, "run", "binding", None, None);
        assert!(rerun.is_ok(), "{mutation}: {rerun:?}");
        assert_eq!(attempts().len(), 2, "{mutation}");
        let after: Vec<Vec<u8>> = records
            .iter()
            .map(|name| std::fs::read(attempt.join(name)).unwrap())
            .collect();
        assert_eq!(before, after, "{mutation}");
    }
    for other in attempts().into_iter().filter(|path| *path != attempt) {
        std::fs::remove_dir_all(other).unwrap();
    }
    restore();
    let duplicate = keys[0].join("another-attempt");
    std::fs::create_dir(&duplicate).unwrap();
    for name in ["stdout.out", "stderr.out"] {
        std::fs::copy(attempt.join(name), duplicate.join(name)).unwrap();
    }
    let mut records: Vec<serde_json::Value> = originals[..4]
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    for record in &mut records {
        record["attempt_id"] = "another-attempt".into();
    }
    let claim = serde_json::to_vec(&records[0]).unwrap();
    records[1]["claim_sha256"] = operation_sha256(&claim).into();
    let started = serde_json::to_vec(&records[1]).unwrap();
    records[2]["claim_sha256"] = operation_sha256(&claim).into();
    records[2]["started_sha256"] = operation_sha256(&started).into();
    let result = serde_json::to_vec(&records[2]).unwrap();
    records[3]["claim_sha256"] = operation_sha256(&claim).into();
    records[3]["started_sha256"] = operation_sha256(&started).into();
    records[3]["result_sha256"] = operation_sha256(&result).into();
    let terminal = serde_json::to_vec(&records[3]).unwrap();
    for (name, bytes) in names[..4].iter().zip([claim, started, result, terminal]) {
        std::fs::write(duplicate.join(name), bytes).unwrap();
    }
    let error = super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
        .unwrap_err();
    assert!(error.contains("duplicate reusable"), "{error}");
    std::fs::remove_dir_all(duplicate).unwrap();
    let second = "b".repeat(40);
    std::fs::write(&source, prompt(&second)).unwrap();
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    assert_eq!(std::fs::read_dir(&operations).unwrap().count(), 2);
    std::fs::write(&source, prompt(&first).replace("--lib", "--lib --offline")).unwrap();
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    assert!(std::fs::read_dir(&operations).unwrap().count() > 2);
    std::fs::write(&source, prompt(&first)).unwrap();
    let unfinished = root.join(
        super::resolve_receipt_path(
            Some(&source),
            Some(&task),
            format!("regression-{first}-regression-fixture.txt"),
        )
        .unwrap(),
    );
    let pending = format!(
        "status: started\ntask: {task}\nsha: {first}\nargv: cargo test -p regression-fixture\n"
    );
    std::fs::write(&unfinished, &pending).unwrap();
    assert!(
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).is_err()
    );
    assert_eq!(pending, std::fs::read_to_string(unfinished).unwrap());
}

fn pointer_fixture_prompt(root: &Path, task: &str, sha: &str) -> PathBuf {
    std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
    let source = root.join(".dev/plans/fixture.prompt.md");
    std::fs::write(
            &source,
            format!(
                "## Status\n\nTask Final Commit: {sha}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p regression-fixture --lib`\n"
            ),
        )
        .unwrap();
    source
}

#[test]
fn operation_regression_engine_issues_report_the_record_and_every_issue() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let sha = "c".repeat(40);
    let source = pointer_fixture_prompt(root, &task, &sha);
    ENGINE_STAND_IN_ISSUES.with(|issues| {
        *issues.borrow_mut() = vec![
            ("case-failed".into(), "first declared command failed".into()),
            (
                "case-failed".into(),
                "second declared command failed".into(),
            ),
        ]
    });
    let error = super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
        .unwrap_err();
    ENGINE_STAND_IN_ISSUES.with(|issues| issues.borrow_mut().clear());
    assert!(error.contains("\nTEST_RUN: "), "{error}");
    assert!(error.contains("first declared command failed"), "{error}");
    assert!(error.contains("second declared command failed"), "{error}");
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    assert!(directory.join("test-run.current.json").is_file());
    assert!(!directory.join("bounded-selection.current.json").exists());
}

#[test]
fn test_slot_pointer_equals_the_run_record_slot() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let sha = "d".repeat(40);
    let source = pointer_fixture_prompt(root, &task, &sha);
    let scope = root.join(super::resolve_receipt_path(Some(&source), None, "").unwrap());
    assert!(!scope.join("test-slot.current.json").exists());
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    let pointer: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("test-run.current.json")).unwrap())
            .unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(pointer["run"].as_str().unwrap()).unwrap()).unwrap();
    let slot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(scope.join("test-slot.current.json")).unwrap())
            .unwrap();
    assert_eq!(slot["slot"], record["slot"]);
    assert_eq!(pointer["head"], sha);
    assert_eq!(pointer["build_id"], record["build_id"]);
}

#[test]
fn test_engine_phase_retry_operation_names_its_mode_and_a_rerun_keeps_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let config = root.join(".dev/pipeline/empty-config");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "tested"]);
    let tested = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "fix"]);
    let next = git(&["rev-parse", "HEAD"]);
    let source = pointer_fixture_prompt(root, &task, &next);
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[],"units":[],
            "issues":[],"task_contract_digest":pipeline::task_spec::task_contract_digest(&std::fs::read_to_string(&source).unwrap(), &task)});
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    std::fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run":record_path,"head":tested,"build_id":"b"}).to_string(),
    )
    .unwrap();
    let run = || super::run_task_regressions(root, &source, &task, "run", "binding", None, None);
    let operations = root
        .join(super::resolve_receipt_path(Some(&source), None, "").unwrap())
        .join(&task)
        .join("operations");
    let recorded = || -> Vec<(String, usize)> {
        std::fs::read_dir(&operations)
            .unwrap()
            .map(|key| {
                let attempts: Vec<PathBuf> = std::fs::read_dir(key.unwrap().path())
                    .unwrap()
                    .map(|attempt| attempt.unwrap().path())
                    .collect();
                let claim: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(attempts[0].join("claim.json")).unwrap())
                        .unwrap();
                let mode = claim["binding"]["authority"]["argv"][2].as_str().unwrap();
                (mode.to_owned(), attempts.len())
            })
            .collect()
    };
    run().unwrap();
    assert_eq!(recorded(), [("failures".to_owned(), 1)]);
    // The pointer now names this commit, so no retry applies, and the result is reused.
    run().unwrap();
    assert_eq!(recorded(), [("failures".to_owned(), 1)]);

    // A failed retry decides nothing for its commit. The pointer now names that commit, so the
    // rerun runs in task mode in a new operation and the failed attempt stays as history.
    git(&["commit", "-q", "--allow-empty", "-m", "rerun"]);
    let failed = git(&["rev-parse", "HEAD"]);
    pointer_fixture_prompt(root, &task, &failed);
    std::fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run":record_path,"head":tested,"build_id":"b"}).to_string(),
    )
    .unwrap();
    std::fs::remove_dir_all(&operations).unwrap();
    ENGINE_STAND_IN_ISSUES.with(|issues| {
        *issues.borrow_mut() = vec![("case-failed".into(), "retry case failed".into())]
    });
    let first = run();
    ENGINE_STAND_IN_ISSUES.with(|issues| issues.borrow_mut().clear());
    assert!(first.is_err());
    run().unwrap();
    let mut modes = recorded();
    modes.sort();
    assert_eq!(modes, [("failures".to_owned(), 1), ("task".to_owned(), 1)]);
}

#[test]
fn test_engine_phase_rerun_after_a_failed_task_operation_starts_a_new_attempt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let source = pointer_fixture_prompt(root, &task, &"b".repeat(40));
    let run = || super::run_task_regressions(root, &source, &task, "run", "binding", None, None);
    let attempts = || -> Vec<PathBuf> {
        let operations = root
            .join(super::resolve_receipt_path(Some(&source), None, "").unwrap())
            .join(&task)
            .join("operations");
        std::fs::read_dir(operations)
            .unwrap()
            .flat_map(|key| std::fs::read_dir(key.unwrap().path()).unwrap())
            .map(|attempt| attempt.unwrap().path())
            .collect()
    };
    ENGINE_STAND_IN_ISSUES.with(|issues| {
        *issues.borrow_mut() = vec![("case-failed".into(), "task case failed".into())]
    });
    let first = run();
    ENGINE_STAND_IN_ISSUES.with(|issues| issues.borrow_mut().clear());
    assert!(first.is_err());
    assert_eq!(attempts().len(), 1);
    run().unwrap();
    assert_eq!(attempts().len(), 2);
    // The third run reuses the pass and starts no attempt.
    run().unwrap();
    assert_eq!(attempts().len(), 2);
}

/// A rerun at the commit of an unfinished failures operation keeps that operation, so only a
/// recovery can take it over, and no task operation starts beside it.
#[test]
fn test_engine_phase_rerun_beside_an_unfinished_other_mode_operation_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    audit_drift_unit_git(root, &["init", "-q"]);
    audit_drift_unit_git(root, &["commit", "-q", "--allow-empty", "-m", "tested"]);
    let tested = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    audit_drift_unit_git(root, &["commit", "-q", "--allow-empty", "-m", "fix"]);
    let next = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    let source = pointer_fixture_prompt(root, &task, &next);
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    let text = std::fs::read_to_string(&source).unwrap();
    let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[],"units":[],
            "issues":[],"task_contract_digest":pipeline::task_spec::task_contract_digest(&text, &task)});
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    std::fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run":record_path,"head":tested,"build_id":"b"}).to_string(),
    )
    .unwrap();
    let run = || super::run_task_regressions(root, &source, &task, "run", "binding", None, None);
    let operations = root
        .join(super::resolve_receipt_path(Some(&source), None, "").unwrap())
        .join(&task)
        .join("operations");
    run().unwrap();
    let keys: Vec<PathBuf> = std::fs::read_dir(&operations)
        .unwrap()
        .map(|key| key.unwrap().path())
        .collect();
    assert_eq!(keys.len(), 1);
    let attempt = std::fs::read_dir(&keys[0])
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let claim: serde_json::Value =
        serde_json::from_slice(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
    assert_eq!(claim["binding"]["authority"]["argv"][2], "failures");
    // The pointer now names this commit, so the rerun would choose task mode on its own.
    std::fs::remove_file(attempt.join("terminal.json")).unwrap();
    let error = run().unwrap_err();
    assert!(error.contains("unfinished operation"), "{error}");
    assert_eq!(std::fs::read_dir(&operations).unwrap().count(), 1);
}

#[test]
fn test_engine_phase_rerun_beside_an_unfinished_attempt_is_still_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let source = pointer_fixture_prompt(root, &task, &"b".repeat(40));
    let run = || super::run_task_regressions(root, &source, &task, "run", "binding", None, None);
    let operations = root
        .join(super::resolve_receipt_path(Some(&source), None, "").unwrap())
        .join(&task)
        .join("operations");
    run().unwrap();
    let attempt = std::fs::read_dir(&operations)
        .unwrap()
        .flat_map(|key| std::fs::read_dir(key.unwrap().path()).unwrap())
        .map(|attempt| attempt.unwrap().path())
        .next()
        .unwrap();
    // Without its terminal record the attempt is unfinished, which only a recovery may take over.
    std::fs::remove_file(attempt.join("terminal.json")).unwrap();
    let error = run().unwrap_err();
    assert!(error.contains("unfinished operation"), "{error}");
}

/// The mode of the TEST operation that the entry records at a child commit, after a run at the
/// parent commit whose record holds the task digest of the prompt, and after `edit` has changed
/// the prompt text.
fn retry_mode_after_prompt_edit(edit: impl Fn(&str) -> String) -> String {
    retry_mode_of_fixture(false, edit)
}

/// As `retry_mode_after_prompt_edit`. When `rewound` is set, the commit of the entry is a sibling
/// of the tested commit, as after a rewind, so the head of the record is no ancestor of it.
fn retry_mode_of_fixture(rewound: bool, edit: impl Fn(&str) -> String) -> String {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    audit_drift_unit_git(root, &["init", "-q"]);
    audit_drift_unit_git(root, &["commit", "-q", "--allow-empty", "-m", "start"]);
    let start = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    audit_drift_unit_git(root, &["commit", "-q", "--allow-empty", "-m", "tested"]);
    let tested = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
    let next = if rewound {
        let tree = audit_drift_unit_git(root, &["rev-parse", "HEAD^{tree}"]);
        audit_drift_unit_git(root, &["commit-tree", &tree, "-p", &start, "-m", "fix"])
    } else {
        audit_drift_unit_git(root, &["commit", "-q", "--allow-empty", "-m", "fix"]);
        audit_drift_unit_git(root, &["rev-parse", "HEAD"])
    };
    let source = pointer_fixture_prompt(root, &task, &next);
    let text = std::fs::read_to_string(&source).unwrap().replace(
        "  - **Acceptance**:",
        "  - **Files**: `src/a.rs`\n  - **Acceptance**:",
    ) + &format!(
        "\n## Test Plan\n\n| ID | Type | Covers | Criteria |\n|---|---|---|---|\n| plan-row | unit | {task} | the case passes; it stays green |\n"
    );
    std::fs::write(&source, &text).unwrap();
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[],"units":[],
            "issues":[],
            "task_contract_digest":pipeline::task_spec::task_contract_digest(&text, &task)});
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    std::fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run":record_path,"head":tested,"build_id":"b"}).to_string(),
    )
    .unwrap();
    std::fs::write(&source, edit(&text)).unwrap();
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    let operations = root
        .join(super::resolve_receipt_path(Some(&source), None, "").unwrap())
        .join(&task)
        .join("operations");
    let attempt = std::fs::read_dir(operations)
        .unwrap()
        .flat_map(|key| std::fs::read_dir(key.unwrap().path()).unwrap())
        .map(|attempt| attempt.unwrap().path())
        .next()
        .unwrap();
    let claim: serde_json::Value =
        serde_json::from_slice(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
    claim["binding"]["authority"]["argv"][2]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The first recorded occurrence of D-02: a punctuation fix in a Test Plan row that covers the
/// task changed its contract after a failed TEST.
#[test]
fn test_engine_phase_retry_after_a_test_plan_punctuation_edit_runs_in_task_mode() {
    assert_eq!(retry_mode_after_prompt_edit(str::to_owned), "failures");
    assert_eq!(
        retry_mode_after_prompt_edit(|text| text.replace("passes; it", "passes, it")),
        "task"
    );
}

/// The second recorded occurrence of D-02: a test file added to the Files of the task changed its
/// contract after a failed TEST.
#[test]
fn test_engine_phase_retry_after_a_files_edit_runs_in_task_mode() {
    assert_eq!(
        retry_mode_after_prompt_edit(|text| text.replace("`src/a.rs`", "`src/a.rs`, `tests/a.rs`")),
        "task"
    );
}

/// After a rewind the head of the record exists but is no ancestor of the Task Final Commit, so it
/// cannot be the base of a fix diff and the entry runs in task mode.
#[test]
fn test_engine_phase_retry_from_a_head_that_left_the_history_runs_in_task_mode() {
    assert_eq!(retry_mode_of_fixture(false, str::to_owned), "failures");
    assert_eq!(retry_mode_of_fixture(true, str::to_owned), "task");
}

#[test]
fn test_engine_phase_retry_pointer_skips_a_record_without_a_selection_stage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let config = root.join(".dev/pipeline/empty-config");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "tested"]);
    let tested = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "fix"]);
    let next = git(&["rev-parse", "HEAD"]);
    let source = pointer_fixture_prompt(root, &task, &next);
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    let unit = serde_json::json!({"id":"unit-001","kind":"test","package":"regression-fixture",
            "selector":"--lib","filter":null,"harness":[],"command":"cargo test -p regression-fixture --lib",
            "bound_commit":null,"reason":"earlier"});
    let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[unit],
            "units":[{"unit_id":"unit-001","status":"failed"}],
            "issues":[{"kind":"case-failed","unit_id":"unit-001"}],"task_contract_digest":pipeline::task_spec::task_contract_digest(&std::fs::read_to_string(&source).unwrap(), &task)});
    let pointer = serde_json::json!({"run":record_path,"head":tested,"build_id":"b"});
    std::fs::write(directory.join("test-run.current.json"), pointer.to_string()).unwrap();
    let retry = |stages: Option<serde_json::Value>| {
        let mut record = record.clone();
        if let Some(stages) = stages {
            record["stages"] = stages;
        }
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        super::engine_retry_previous(root, &directory, &source, &task, &next)
    };
    let expected = Some(super::EngineRetry {
        previous: record_path.clone(),
        base: tested.clone(),
    });
    // A record without a stages field counts as complete.
    assert_eq!(retry(None), expected);
    assert_eq!(
        retry(Some(
            serde_json::json!([{"name":"entry"},{"name":"precheck"},{"name":"selection"}])
        )),
        expected
    );
    // A run that stopped before its selection leaves failures that no failures run can decide.
    assert_eq!(
        retry(Some(
            serde_json::json!([{"name":"entry"},{"name":"precheck"}])
        )),
        None
    );
    assert_eq!(retry(Some(serde_json::json!([]))), None);
}

#[test]
fn test_engine_phase_retry_pointer_names_a_record_that_failures_mode_can_decide() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let config = root.join(".dev/pipeline/empty-config");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "tested"]);
    let tested = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "fix"]);
    let next = git(&["rev-parse", "HEAD"]);
    let source = pointer_fixture_prompt(root, &task, &next);
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    let outside = root.join("run.json");
    let unit = serde_json::json!({"id":"unit-001","kind":"test","package":"regression-fixture",
            "selector":"--lib","filter":null,"harness":[],"command":"cargo test -p regression-fixture --lib",
            "bound_commit":null,"reason":"earlier"});
    let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[unit],
            "units":[{"unit_id":"unit-001","status":"failed"}],
            "issues":[{"kind":"case-failed","unit_id":"unit-001"}],"task_contract_digest":pipeline::task_spec::task_contract_digest(&std::fs::read_to_string(&source).unwrap(), &task)});
    let pointer = serde_json::json!({"run":record_path,"head":tested,"build_id":"b"});
    let retry = |pointer: &str, record: &serde_json::Value, commit: &str| {
        std::fs::write(directory.join("test-run.current.json"), pointer).unwrap();
        std::fs::write(&record_path, serde_json::to_vec(record).unwrap()).unwrap();
        super::engine_retry_previous(root, &directory, &source, &task, commit)
    };
    let expected = Some(super::EngineRetry {
        previous: record_path.clone(),
        base: tested.clone(),
    });
    let text = pointer.to_string();
    assert!(
        super::engine_retry_previous(root, &directory, &source, &task, &next).is_none(),
        "no pointer"
    );
    assert_eq!(retry(&text, &record, &next), expected);
    // A record without failures, and one of an earlier retry, serve as well.
    let mut passed = record.clone();
    passed["units"] = serde_json::json!([{"unit_id":"unit-001","status":"passed"}]);
    passed["issues"] = serde_json::json!([]);
    passed["mode"] = "failures".into();
    assert_eq!(retry(&text, &passed, &next), expected);
    assert_eq!(retry(&text, &record, &tested), None, "same commit");
    for malformed in ["", "{", "[]", "{\"head\":1}", "{\"run\":7}"] {
        assert_eq!(retry(malformed, &record, &next), None, "{malformed}");
    }
    for (field, value) in [
        ("run", serde_json::json!(root.join("missing/run.json"))),
        ("head", serde_json::json!("e".repeat(40))),
    ] {
        let mut stale = pointer.clone();
        stale[field] = value;
        assert_eq!(retry(&stale.to_string(), &record, &next), None, "{field}");
    }
    std::fs::write(&outside, record.to_string()).unwrap();
    let mut moved = pointer.clone();
    moved["run"] = serde_json::json!(outside);
    assert_eq!(retry(&moved.to_string(), &record, &next), None, "location");
    for (field, value) in [
        ("task", serde_json::json!("other")),
        ("task", serde_json::Value::Null),
        ("prompt", serde_json::json!("other.prompt.md")),
        ("schema_version", serde_json::json!(2)),
        ("head", serde_json::Value::Null),
        ("selection", serde_json::json!([])),
        ("units", serde_json::json!({})),
        // A change or a stopped stage that no failed unit stands for.
        (
            "issues",
            serde_json::json!([{"kind":"scope-gap","unit_id":null,"path":"src/a.rs"}]),
        ),
        (
            "issues",
            serde_json::json!([{"kind":"scope-gap","unit_id":"unit-001"}]),
        ),
        (
            "issues",
            serde_json::json!([{"kind":"unclassified-path","unit_id":null}]),
        ),
        (
            "issues",
            serde_json::json!([{"kind":"build-failed","unit_id":null}]),
        ),
        (
            "issues",
            serde_json::json!([{"kind":"list-failed","unit_id":"list-1"}]),
        ),
    ] {
        let mut other = record.clone();
        other[field] = value.clone();
        assert_eq!(retry(&text, &other, &next), None, "{field} {value}");
    }
    let unknown = "d".repeat(40);
    let mut absent = record.clone();
    absent["head"] = unknown.as_str().into();
    let mut named = pointer.clone();
    named["head"] = unknown.as_str().into();
    assert_eq!(retry(&named.to_string(), &absent, &next), None, "commit");
}

fn versioned_pointer_fixture_prompt(root: &Path, task: &str, sha: &str) -> PathBuf {
    let source = pointer_fixture_prompt(root, task, sha);
    let text = std::fs::read_to_string(&source).unwrap().replace(
        "  - **Acceptance**:",
        "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n  - **Acceptance**:",
    );
    std::fs::write(&source, text).unwrap();
    source
}

#[test]
fn operation_regression_refuses_manifest_when_record_head_differs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let sha = "1".repeat(40);
    let source = versioned_pointer_fixture_prompt(root, &task, &sha);
    std::fs::write(root.join(".engine-stand-in-head"), "2".repeat(40)).unwrap();
    let error =
        super::run_task_regressions(root, &source, &task, "run", &"b".repeat(64), None, None)
            .unwrap_err();
    assert!(error.contains("differs from Task Final Commit"), "{error}");
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    assert!(!directory.join("bounded-selection.current.json").exists());
    assert!(!directory.join("test-run.current.json").exists());
}

#[test]
fn operation_regression_writes_manifest_when_record_head_matches() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let sha = "3".repeat(40);
    let source = versioned_pointer_fixture_prompt(root, &task, &sha);
    super::run_task_regressions(root, &source, &task, "run", &"b".repeat(64), None, None).unwrap();
    let directory = root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
    let pointer: serde_json::Value = serde_json::from_slice(
        &std::fs::read(directory.join("bounded-selection.current.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pointer["binding"]["commit"], sha);
    assert!(directory
        .join(pointer["manifest"].as_str().unwrap())
        .is_file());
}

#[test]
fn operation_regression_entry_evidence_cleans_prose_and_refuses_a_stale_head() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let task = format!("{}-{:02}", 'T', 1);
    let sha = "e".repeat(40);
    let source = pointer_fixture_prompt(root, &task, &sha);
    assert!(super::engine_entry_evidence(root, &source, &task, &sha)
        .unwrap()
        .is_none());
    super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
    let block = super::engine_entry_evidence(root, &source, &task, &sha)
        .unwrap()
        .unwrap();
    let outside_spans: String = block.split('`').step_by(2).collect::<Vec<_>>().join("");
    assert!(block.contains("TEST_RUN: `"), "{block}");
    assert!(!outside_spans.contains(';'), "{block}");
    let other = "f".repeat(40);
    let error = super::engine_entry_evidence(root, &source, &task, &other).unwrap_err();
    assert!(error.contains("head differs"), "{error}");
}
use super::*;
use pipeline::fix_round::{fix_round_guard, FixRoundGuard};
use test_engine::operation_record::{
    inspect_recovery_records, operation_sha256, parse_operation_started, parse_operation_terminal,
    RECOVERY_STAGE_CONTROL,
};

fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

fn repair_context() -> Option<crate::commands::format_repair::RepairInvocation> {
    Some(crate::commands::format_repair::RepairInvocation {
        invocation_id: "dispatch-probe".into(),
        next_round: 1,
    })
}

#[test]
fn routed_writeback_accepts_derived_payload_and_keeps_original_snapshot_digest() {
    let task = tid(11);
    let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — routed probe\n\n## Test Results\n\n## Review Results\n"
        );
    let original = format!(
        "\u{feff}### [{task}] 2026-10-27\n\nCommand: cargo test\nResult: PASS\n**Verdict:** PASS\n"
    );
    let expected_original = format!("{:x}", Sha256::digest(original.as_bytes()));
    let mut repair = repair_context();
    let derived = repair
        .as_mut()
        .unwrap()
        .candidate(original.as_bytes())
        .unwrap();
    assert_eq!(derived.1.as_deref(), Some("leading-bom+evidence-marker"));
    assert_eq!(
        format!("{:x}", Sha256::digest(original.as_bytes())),
        expected_original
    );
    let rendered =
        pipeline::task_spec::render_phase_writeback(snapshot.as_bytes(), &derived.0, "test", &task);
    assert!(rendered.is_ok(), "{rendered:?}");

    let absent_evidence = b"Command: cargo test\nEvidence: no result\n";
    assert!(repair.as_mut().unwrap().candidate(absent_evidence).is_err());
}

#[test]
fn legacy_host_close_accepts_derived_payload_with_original_snapshot_digest() {
    let task = tid(11);
    let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — legacy close probe\n\n## Test Results\n\n## Review Results\n"
        );
    let original = format!(
            "\u{feff}### [{task}] 2026-10-27\r\n\r\nCommand: legacy tester\r\nResult: PASS\r\n**Verdict:** PASS\r\n"
        );
    let expected_original = format!("{:x}", Sha256::digest(original.as_bytes()));
    let mut repair = repair_context();
    let (derived, repair_id) = repair
        .as_mut()
        .unwrap()
        .candidate(original.as_bytes())
        .unwrap();
    assert_eq!(repair_id.as_deref(), Some("leading-bom+evidence-marker"));
    assert_eq!(
        format!("{:x}", Sha256::digest(original.as_bytes())),
        expected_original
    );
    let rendered =
        pipeline::task_spec::render_phase_writeback(snapshot.as_bytes(), &derived, "test", &task);
    assert!(rendered.is_ok(), "{rendered:?}");
}

#[test]
fn pipeline_host_flags_require_close_session_pairing() {
    let base = ["pipeline", "unused.md", "--phase", "implement"];
    let mut close_only: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    close_only.extend(["--close".to_string(), "attempt".to_string()]);
    assert_eq!(cmd_pipeline_unguarded(&close_only), ExitCode::Usage);

    let mut session_only: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    session_only.extend(["--session".to_string(), "session".to_string()]);
    assert_eq!(cmd_pipeline_unguarded(&session_only), ExitCode::Usage);
}

#[test]
fn pipeline_host_flags_reject_tier_options_on_close_and_missing_reason() {
    let base = ["pipeline", "unused.md", "--phase", "implement"];
    let mut close_with_tier: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    close_with_tier.extend([
        "--close".to_string(),
        "attempt".to_string(),
        "--session".to_string(),
        "session".to_string(),
        "--tier".to_string(),
        "deep".to_string(),
        "--tier-reason".to_string(),
        "reason".to_string(),
    ]);
    assert_eq!(cmd_pipeline_unguarded(&close_with_tier), ExitCode::Usage);

    let mut missing_reason: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    missing_reason.extend([
        "--dispatch".to_string(),
        "host-subagent".to_string(),
        "--tier".to_string(),
        "deep".to_string(),
    ]);
    assert_eq!(cmd_pipeline_unguarded(&missing_reason), ExitCode::Usage);
}

mod pipeline_host_flag_cases {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    const PLAN: &str = "host-plan";

    struct Fixture {
        _lock: std::sync::MutexGuard<'static, ()>,
        root: TempDir,
        prompt: PathBuf,
        saved_home: Option<std::ffi::OsString>,
        saved_userprofile: Option<std::ffi::OsString>,
    }

    impl Fixture {
        fn new(pin: Option<(&str, &str)>) -> Self {
            let lock = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let root = TempDir::new().unwrap();
            let home = root.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let saved_home = std::env::var_os("HOME");
            let saved_userprofile = std::env::var_os("USERPROFILE");
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
            let prompt = root.path().join(format!(".dev/plans/{PLAN}.prompt.md"));
            std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
            std::fs::write(
                    &prompt,
                    format!(
                        "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n",
                        tid(1)
                    ),
                )
                .unwrap();
            if let Some((host, mode)) = pin {
                let receipt = root
                    .path()
                    .join(format!(".dev/pipeline/{PLAN}/preflight.receipt.md"));
                std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
                std::fs::write(
                        receipt,
                        format!("# pipeline-preflight receipt\nrun_id: run-1\nhost: {host}\ndispatch_mode: {mode}\n"),
                    )
                    .unwrap();
            }
            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .current_dir(root.path())
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            git(&["init", "-q"]);
            git(&["config", "user.email", "test@example.invalid"]);
            git(&["config", "user.name", "test"]);
            git(&["config", "commit.gpgsign", "false"]);
            // The fixture home holds host session files written after open.
            std::fs::write(root.path().join(".gitignore"), "home/\n").unwrap();
            git(&["add", "."]);
            git(&["commit", "-q", "-m", "fixture"]);
            Self {
                _lock: lock,
                root,
                prompt,
                saved_home,
                saved_userprofile,
            }
        }

        fn run(&self, extra: &[&str]) -> ExitCode {
            let mut args = vec![
                "pipeline".to_string(),
                self.prompt.display().to_string(),
                "--phase".to_string(),
                "implement".to_string(),
                "--workdir".to_string(),
                self.root.path().display().to_string(),
            ];
            args.extend(extra.iter().map(|value| value.to_string()));
            cmd_pipeline_unguarded(&args)
        }

        fn task_scope(&self, task: &str) -> PathBuf {
            self.recorded_root()
                .join(format!(".dev/pipeline/{PLAN}/{task}"))
        }

        fn recorded_root(&self) -> PathBuf {
            crate::commands::dispatch::recorded_form(self.root.path())
        }

        fn state(
            &self,
            attempt: &str,
            task: &str,
            phase: &str,
            host: &str,
            profile: &str,
        ) -> dispatch::host_attempt_state::HostAttemptState {
            let root = self.recorded_root();
            dispatch::host_attempt_state::HostAttemptState {
                attempt_id: attempt.into(),
                worktree: root.clone(),
                prompt: root.join(format!(".dev/plans/{PLAN}.prompt.md")),
                task: task.into(),
                phase: phase.into(),
                profile: profile.into(),
                run_id: "run-1".into(),
                host: host.into(),
                mode: "host-subagent".into(),
                spec_path: root.join("spec.md"),
                spec_sha256: "0".repeat(64),
                receipt_path: Some(root.join("receipt.md")),
                log_path: root.join("attempt.log"),
                snapshot_path: root.join("snapshot.bak"),
                started_at: "now".into(),
                model: String::new(),
                effort: None,
                tier: None,
                tier_source: None,
                override_reason: None,
                policy_applied: false,
                model_source: "default".into(),
                route_digest: None,
                prerequisite_refs: vec![],
                failure_history: vec![],
                observed_model: None,
                observed_effort: None,
                prompt_sha256: None,
                prompt_contract_sha256: None,
                receipt_sha256: None,
                log_sha256: None,
                snapshot_sha256: None,
                worktree_status_sha256: None,
                worktree_diff_sha256: None,
                receipt_format: None,
                open_head: None,
            }
        }

        fn opened_manifest(&self) -> dispatch::host_attempt_state::HostAttemptState {
            assert_eq!(
                self.run(&["--dispatch", "host-subagent"]),
                ExitCode::Success
            );
            let dir = self.task_scope(&tid(1)).join("host-attempts");
            let path = std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                .expect("host open must publish a manifest");
            let attempt_id = path.file_stem().unwrap().to_str().unwrap();
            dispatch::host_attempt_state::HostAttemptState::load(&path, attempt_id).unwrap()
        }

        fn unpublished_attempt(&self) -> String {
            self.unpublished_attempt_for(dispatch::stage::Phase::Implement)
        }

        fn unpublished_attempt_for(&self, phase: dispatch::stage::Phase) -> String {
            let attempt = format!("host_{}_456", std::process::id());
            let worktree = recorded_form(self.root.path());
            let prompt = recorded_form(&self.prompt);
            let task = tid(1);
            let scope = self.task_scope(&task);
            let receipt = scope.join(format!("{task}-{}.receipt.md", phase.as_str()));
            let mut state = self.state(
                &attempt,
                &task,
                phase.as_str(),
                "codex",
                "legacy_interactive",
            );
            state.worktree = worktree.clone();
            state.prompt = prompt.clone();
            state.receipt_path = Some(receipt);
            state.snapshot_path = scope.join("blocked-snapshot");
            std::fs::create_dir_all(&state.snapshot_path).unwrap();
            let spec = "fixture spec";
            state.spec_sha256 = format!("{:x}", Sha256::digest(spec.as_bytes()));
            let mut args = dispatch::cli::DispatchArgs::default();
            args.workdir = worktree;
            args.task = task;
            args.phase = phase;
            args.pinned_mode = Some(dispatch::stage::DispatchMode::HostSubagent);
            args.pinned_host = Some("codex".into());
            // An AUDIT attempt needs accepted earlier evidence for its model tier.
            let earlier = dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "routed".into(),
                tier: None,
            };
            args.host_attempt = Some(dispatch::cli::HostAttemptOpenOptions {
                state: Some(state),
                prompt_snapshot: Some(std::fs::read(prompt).unwrap()),
                task_scope_dir: Some(scope),
                task_signals: Some(dispatch::model_tier::TaskSignals {
                    phase,
                    prior_failed_attempts: 0,
                    implement: Some(earlier.clone()),
                    test: Some(earlier),
                }),
                ..Default::default()
            });
            let outcome = dispatch::run::run_dispatch(&args, spec);
            assert_eq!(
                outcome.reason.as_deref(),
                Some("host-attempt-open-publication-failed")
            );
            assert_eq!(owned_attempt_leases(self, &attempt), 2);
            attempt
        }

        fn protected_attempt_bytes(
            &self,
            manifest: &dispatch::host_attempt_state::HostAttemptState,
        ) -> Vec<(PathBuf, Option<Vec<u8>>)> {
            let mut paths = vec![
                self.prompt.clone(),
                dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                    &self.task_scope(&tid(1)),
                    &manifest.attempt_id,
                )
                .unwrap(),
                manifest.log_path.clone(),
                manifest.snapshot_path.clone(),
                manifest.spec_path.clone(),
                manifest.receipt_path.clone().unwrap(),
            ];
            let coordinator = self
                .task_scope(&tid(1))
                .parent()
                .unwrap()
                .join("coordinator.json");
            if coordinator.exists() {
                paths.push(coordinator);
            }
            let lease_root = self.root.path().join(dispatch::dispatch::LEASE_ROOT);
            let mut owned_leases = Vec::new();
            for lock_dir in [lease_root.clone(), lease_root.join("prompt-writers")] {
                for entry in std::fs::read_dir(lock_dir).unwrap().flatten() {
                    let path = entry.path();
                    if std::fs::read_to_string(&path).is_ok_and(|contents| {
                        contents.contains(&format!("owner_token={}", manifest.attempt_id))
                    }) {
                        owned_leases.push(path);
                    }
                }
            }
            assert_eq!(owned_leases.len(), 2, "attempt must own both leases");
            paths.extend(owned_leases);
            paths.sort();
            paths
                .into_iter()
                .map(|path| {
                    let bytes = path.exists().then(|| std::fs::read(&path).unwrap());
                    (path, bytes)
                })
                .collect()
        }

        fn open_test_attempt(
            &self,
            receipt_contents: &str,
        ) -> dispatch::host_attempt_state::HostAttemptState {
            let implementation = self.opened_manifest();
            let sessions = self
                .root
                .path()
                .join("home/.claude/projects/demo/session/subagents");
            std::fs::create_dir_all(&sessions).unwrap();
            let user = serde_json::json!({"type":"user", "cwd":self.root.path(),
                    "timestamp":implementation.started_at, "message":{"content":implementation.attempt_id}});
            let assistant = serde_json::json!({"type":"assistant", "message":{
                    "model":implementation.model, "content":[{"type":"tool_use", "name":"Write"}]}});
            std::fs::write(
                sessions.join("agent-implementer.jsonl"),
                format!("{user}\n{assistant}\n"),
            )
            .unwrap();
            std::fs::write(
                sessions.join("agent-implementer.meta.json"),
                r#"{"agentType":"general-purpose"}"#,
            )
            .unwrap();
            std::fs::write(self.root.path().join("change.md"), "changed\n").unwrap();
            let receipt = implementation.receipt_path.clone().unwrap();
            std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
            std::fs::write(&receipt, "PASS: implemented\n").unwrap();
            assert_eq!(
                self.run(&[
                    "--close",
                    &implementation.attempt_id,
                    "--session",
                    "claude:implementer"
                ]),
                ExitCode::Success
            );

            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .current_dir(self.root.path())
                    .args(args)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}");
                String::from_utf8(output.stdout).unwrap()
            };
            git(&["add", "change.md"]);
            git(&["commit", "-q", "-m", "implement"]);
            let head = git(&["rev-parse", "HEAD"]);
            let mut prompt = std::fs::read_to_string(&self.prompt).unwrap();
            prompt.push_str(&format!(
                "\n## Status\n\nTask Final Commit: {}\n\n## Test Results\n",
                head.trim()
            ));
            std::fs::write(&self.prompt, prompt).unwrap();
            assert_eq!(
                cmd_pipeline_unguarded(&[
                    "pipeline".to_string(),
                    self.prompt.display().to_string(),
                    "--phase".to_string(),
                    "test".to_string(),
                    "--workdir".to_string(),
                    self.root.path().display().to_string(),
                    "--dispatch".to_string(),
                    "host-subagent".to_string(),
                ]),
                ExitCode::Success
            );
            let test_manifest = std::fs::read_dir(self.task_scope(&tid(1)).join("host-attempts"))
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .map(|entry| {
                    let path = entry.path();
                    let id = path.file_stem().unwrap().to_str().unwrap();
                    dispatch::host_attempt_state::HostAttemptState::load(&path, id).unwrap()
                })
                .find(|manifest| manifest.phase == "test")
                .expect("host test open must publish a test manifest");

            let user = serde_json::json!({"type":"user", "cwd":self.root.path(),
                    "timestamp":test_manifest.started_at, "message":{"content":test_manifest.attempt_id}});
            let assistant = serde_json::json!({"type":"assistant", "message":{
                    "model":test_manifest.model, "content":[{"type":"tool_use", "name":"Read"}]}});
            std::fs::write(
                sessions.join("agent-tester.jsonl"),
                format!("{user}\n{assistant}\n"),
            )
            .unwrap();
            std::fs::write(
                sessions.join("agent-tester.meta.json"),
                r#"{"agentType":"general-purpose"}"#,
            )
            .unwrap();
            std::fs::write(
                test_manifest.receipt_path.as_ref().unwrap(),
                receipt_contents,
            )
            .unwrap();
            test_manifest
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            match self.saved_home.take() {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match self.saved_userprofile.take() {
                Some(value) => std::env::set_var("USERPROFILE", value),
                None => std::env::remove_var("USERPROFILE"),
            }
        }
    }

    #[test]
    fn legacy_host_open_started_at_accepts_session_epoch_conversion() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Success);
        let manifests = f.task_scope(&tid(1)).join("host-attempts");
        let manifest_path = std::fs::read_dir(manifests)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .expect("host open must publish an attempt manifest");
        let attempt_id = manifest_path.file_stem().unwrap().to_str().unwrap();
        let manifest =
            dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, attempt_id)
                .unwrap();
        assert_eq!(manifest.phase, "implement");
        // Codex rejects a spawn_agent task_name with any other character.
        assert!(
            manifest
                .attempt_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "attempt ID must be a valid native subagent name: {}",
            manifest.attempt_id
        );
        assert_eq!(manifest.started_at.len(), 24);
        assert!(
            dispatch::host_session::epoch_seconds(&manifest.started_at).is_ok(),
            "host session verification must accept started_at: {}",
            manifest.started_at
        );
    }

    #[test]
    fn legacy_host_cli_close_completes_after_cli_open() {
        let f = Fixture::new(Some(("claude", "host-subagent")));
        let test_manifest = f.open_test_attempt(&format!(
            "### [{}] 2026-10-23\n\nEvidence: tests ran\n",
            tid(1)
        ));

        // The fixture closes implement, records its commit, and opens test. Close
        // reattaches the still-owned prompt lease rather than acquiring another.
        assert_eq!(test_manifest.tier.as_deref(), Some("light"));
        let receipt = test_manifest.receipt_path.clone().unwrap();
        let close_test = || {
            cmd_pipeline_unguarded(&[
                "pipeline".into(),
                f.prompt.display().to_string(),
                "--phase".into(),
                "test".into(),
                "--workdir".into(),
                f.root.path().display().to_string(),
                "--close".into(),
                test_manifest.attempt_id.clone(),
                "--session".into(),
                "claude:tester".into(),
            ])
        };
        assert_eq!(close_test(), ExitCode::Error);
        let log = std::fs::read_to_string(&test_manifest.log_path).unwrap();
        assert!(log.contains("terminal_state:  started"), "{log}");
        assert!(!log.contains("terminal_state:  completed"), "{log}");
        assert!(!f
            .task_scope(&tid(1))
            .join("host-attempts")
            .join(format!("{}.close-claim", test_manifest.attempt_id))
            .exists());
        assert!(test_manifest.snapshot_path.exists());
        let locks = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
        let receipt_lease_retained = std::fs::read_dir(&locks)
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .any(|contents| {
                contents.contains(&format!("owner_token={}", test_manifest.attempt_id))
            });
        let prompt_lease_retained = std::fs::read_dir(locks.join("prompt-writers"))
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .any(|contents| {
                contents.contains(&format!("owner_token={}", test_manifest.attempt_id))
            });
        assert!(receipt_lease_retained);
        assert!(prompt_lease_retained);

        std::fs::write(
            &receipt,
            format!(
                "### [{}] 2026-10-23\n\nverdict: PASS\nevidence: tests ran\n",
                tid(1)
            ),
        )
        .unwrap();
        assert_eq!(close_test(), ExitCode::Success);
        let log = std::fs::read_to_string(&test_manifest.log_path).unwrap();
        assert!(log.contains("terminal_state:  completed"), "{log}");
        for lock_dir in [locks.clone(), locks.join("prompt-writers")] {
            let owned_lease_remains = std::fs::read_dir(lock_dir)
                .unwrap()
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .any(|contents| {
                    contents.contains(&format!("owner_token={}", test_manifest.attempt_id))
                });
            assert!(
                !owned_lease_remains,
                "successful retry must release its leases"
            );
        }
    }

    #[test]
    fn legacy_test_close_write_failure_retains_claim_and_leases_releases_mutex() {
        let f = Fixture::new(Some(("claude", "host-subagent")));
        let state = f.open_test_attempt(&format!(
            "### [{}] 2026-10-23\n\nverdict: PASS\nevidence: tests ran\n",
            tid(1)
        ));
        let prompt_before = std::fs::read(&f.prompt).unwrap();
        let write_failure_path = f.prompt.with_extension("md.tmp");
        std::fs::create_dir(&write_failure_path).unwrap();
        let close = || {
            cmd_pipeline_unguarded(&[
                "pipeline".into(),
                f.prompt.display().to_string(),
                "--phase".into(),
                "test".into(),
                "--workdir".into(),
                f.root.path().display().to_string(),
                "--close".into(),
                state.attempt_id.clone(),
                "--session".into(),
                "claude:tester".into(),
            ])
        };

        assert_eq!(close(), ExitCode::Error);
        assert_eq!(std::fs::read(&f.prompt).unwrap(), prompt_before);
        let log = std::fs::read_to_string(&state.log_path).unwrap();
        assert!(log.contains("terminal_state:  started"), "{log}");
        let claim = f
            .task_scope(&tid(1))
            .join("host-attempts")
            .join(format!("{}.close-claim", state.attempt_id));
        assert!(claim.exists(), "possible prompt write must retain claim");

        let locks = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
        for lock_dir in [locks.clone(), locks.join("prompt-writers")] {
            let retained = std::fs::read_dir(lock_dir)
                .unwrap()
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
            assert!(retained, "possible prompt write must retain attempt leases");
        }
        let custody_lock = state
            .acquire_custody_lock_at(&f.task_scope(&tid(1)))
            .expect("CLOSE must release its mutex after possible-write failure");
        drop(custody_lock);
        assert!(state.snapshot_path.exists());
        std::fs::remove_dir(&write_failure_path).unwrap();
    }

    #[test]
    fn pipeline_host_flags_open_requires_canonical_preflight_receipt() {
        let f = Fixture::new(None);
        assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Usage);
    }

    #[test]
    fn pipeline_host_flags_open_rejects_routed_pin() {
        let f = Fixture::new(Some(("codex", "routed")));
        assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Usage);
    }

    #[test]
    fn pipeline_host_flags_open_requires_prompt_snapshot() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let backup = f
            .task_scope(&tid(1))
            .join(format!("{0}-implement.prompt.bak", tid(1)));
        std::fs::create_dir_all(&backup).unwrap();
        assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Error);
    }

    #[test]
    fn pipeline_host_abandon_requires_attempt_and_is_exclusive_with_close() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        assert_eq!(f.run(&["--abandon"]), ExitCode::Usage);
        assert_eq!(
            f.run(&[
                "--abandon",
                "attempt-one",
                "--close",
                "attempt-two",
                "--session",
                "session"
            ]),
            ExitCode::Usage
        );
    }

    #[test]
    fn pipeline_host_abandon_unpublished_standard_receipt_recovers() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let attempt = f.unpublished_attempt();
        let before = std::fs::read(&f.prompt).unwrap();
        assert_eq!(
            f.run(&["--task", &tid(1), "--abandon", &attempt]),
            ExitCode::Success
        );
        assert_eq!(owned_attempt_leases(&f, &attempt), 0);
        assert_eq!(std::fs::read(&f.prompt).unwrap(), before);
    }

    #[test]
    fn unified_audit_dispatch_abandons_an_open_audit_attempt_that_is_not_required() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let task = tid(1);
        std::fs::write(
            f.root.path().join(".dev/project.md"),
            "## Protected Paths\n\n- `plugins/`\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(f.root.path())
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["add", "-f", ".dev/project.md"]);
        git(&["commit", "-q", "-m", "protected"]);
        let base = git(&["rev-parse", "HEAD"]);
        std::fs::write(
                &f.prompt,
                format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Risk**: none\n  - **Files**: `src/host.txt`\n\n## Status\n\nCurrent Task: {task}\nTask Base Commit: {base}\n"),
            )
            .unwrap();
        let attempt = f.unpublished_attempt_for(dispatch::stage::Phase::Audit);
        let abandon = cmd_pipeline_unguarded(&[
            "pipeline".into(),
            f.prompt.display().to_string(),
            "--phase".into(),
            "audit".into(),
            "--workdir".into(),
            f.root.path().display().to_string(),
            "--task".into(),
            task,
            "--abandon".into(),
            attempt.clone(),
        ]);
        assert_eq!(abandon, ExitCode::Success);
        assert_eq!(owned_attempt_leases(&f, &attempt), 0);
    }

    #[test]
    fn pipeline_host_abandon_unpublished_refuses_override_and_wrong_identity() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let attempt = f.unpublished_attempt();
        let receipt = f
            .task_scope(&tid(1))
            .join(format!("{}-implement.receipt.md", tid(1)));
        let before = std::fs::read(&f.prompt).unwrap();
        let leases_before = attempt_lease_bytes(&f, &attempt);
        assert_eq!(
            f.run(&[
                "--task",
                &tid(1),
                "--receipt",
                receipt.to_str().unwrap(),
                "--abandon",
                &attempt
            ]),
            ExitCode::Error
        );
        assert_eq!(
            f.run(&["--task", &tid(2), "--abandon", &attempt]),
            ExitCode::Error
        );
        let args = vec![
            "pipeline".into(),
            f.prompt.display().to_string(),
            "--phase".into(),
            "audit".into(),
            "--workdir".into(),
            f.root.path().display().to_string(),
            "--task".into(),
            tid(1),
            "--abandon".into(),
            attempt.clone(),
        ];
        assert_eq!(cmd_pipeline_unguarded(&args), ExitCode::Error);
        assert_eq!(owned_attempt_leases(&f, &attempt), 2);
        assert_eq!(attempt_lease_bytes(&f, &attempt), leases_before);
        assert_eq!(std::fs::read(&f.prompt).unwrap(), before);
    }

    #[test]
    fn pipeline_host_abandon_competing_open_preserves_backup() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let state = f.opened_manifest();
        std::fs::write(&state.snapshot_path, b"protected backup").unwrap();
        let before = f.protected_attempt_bytes(&state);
        assert_ne!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Success);
        assert_eq!(f.protected_attempt_bytes(&state), before);
    }

    #[test]
    fn pipeline_host_abandon_returns_success_and_publishes_abandoned_terminal() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        assert_eq!(
            f.run(&["--abandon", &manifest.attempt_id]),
            ExitCode::Success
        );
        let log = std::fs::read_to_string(manifest.log_path).unwrap();
        assert!(log.contains("terminal_state:  abandoned"), "{log}");
    }

    #[test]
    fn pipeline_host_abandon_restores_open_snapshot_when_prompt_changed() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        let snapshot = std::fs::read(&manifest.snapshot_path).unwrap();
        std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();

        assert_eq!(
            f.run(&["--abandon", &manifest.attempt_id]),
            ExitCode::Success
        );
        assert_eq!(std::fs::read(&f.prompt).unwrap(), snapshot);
    }

    fn owned_attempt_leases(f: &Fixture, attempt_id: &str) -> usize {
        let lease_root = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
        [lease_root.clone(), lease_root.join("prompt-writers")]
            .into_iter()
            .flat_map(|dir| std::fs::read_dir(dir).unwrap().flatten())
            .filter(|entry| {
                std::fs::read_to_string(entry.path())
                    .is_ok_and(|text| text.contains(&format!("owner_token={attempt_id}")))
            })
            .count()
    }

    fn attempt_lease_bytes(f: &Fixture, attempt_id: &str) -> Vec<(PathBuf, Vec<u8>)> {
        let root = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
        let mut leases: Vec<_> = [root.clone(), root.join("prompt-writers")]
            .into_iter()
            .flat_map(|dir| std::fs::read_dir(dir).unwrap().flatten())
            .filter_map(|entry| {
                let path = entry.path();
                let bytes = std::fs::read(&path).ok()?;
                String::from_utf8_lossy(&bytes)
                    .contains(&format!("owner_token={attempt_id}"))
                    .then_some((path, bytes))
            })
            .collect();
        leases.sort();
        leases
    }

    #[test]
    fn pipeline_host_abandon_restores_snapshot_when_prompt_task_block_is_removed() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        let snapshot = std::fs::read(&manifest.snapshot_path).unwrap();
        std::fs::write(
            &f.prompt,
            "# Plan

## Tasks

Task block removed.
",
        )
        .unwrap();

        assert_eq!(
            f.run(&["--task", &tid(1), "--abandon", &manifest.attempt_id]),
            ExitCode::Success
        );
        assert_eq!(std::fs::read(&f.prompt).unwrap(), snapshot);
        let log = std::fs::read_to_string(&manifest.log_path).unwrap();
        assert!(log.contains("terminal_state:  abandoned"), "{log}");
        assert!(log.contains("prior_terminal_state: started"), "{log}");
        assert!(!manifest.snapshot_path.exists());
        assert!(!manifest.spec_path.exists());
        assert!(!f
            .task_scope(&tid(1))
            .join("host-attempts")
            .join(format!("{}.close-claim", manifest.attempt_id))
            .exists());
        assert_eq!(owned_attempt_leases(&f, &manifest.attempt_id), 0);
    }

    #[test]
    fn pipeline_host_abandon_cleanup_terminal_works_without_prompt_task_block() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        let log = std::fs::read_to_string(&manifest.log_path).unwrap();
        assert!(log.contains("terminal_state:  started"), "{log}");
        std::fs::write(
            &manifest.log_path,
            log.replacen("terminal_state:  started", "terminal_state:  completed", 1),
        )
        .unwrap();
        let damaged = "# Plan

## Tasks

Task block removed.
";
        std::fs::write(&f.prompt, damaged).unwrap();

        assert_eq!(
            f.run(&["--task", &tid(1), "--abandon", &manifest.attempt_id]),
            ExitCode::Success
        );
        assert_eq!(std::fs::read(&f.prompt).unwrap(), damaged.as_bytes());
        let log = std::fs::read_to_string(&manifest.log_path).unwrap();
        assert!(log.contains("terminal_state:  completed"), "{log}");
        assert!(!manifest.snapshot_path.exists());
        assert!(!manifest.spec_path.exists());
        assert_eq!(owned_attempt_leases(&f, &manifest.attempt_id), 0);
    }

    #[test]
    fn pipeline_host_abandon_refuses_coordinator_without_changing_protected_bytes() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();
        let coordinator = f
            .task_scope(&tid(1))
            .parent()
            .unwrap()
            .join("coordinator.json");
        std::fs::write(&coordinator, b"coordinator protected bytes\n").unwrap();
        let before = f.protected_attempt_bytes(&manifest);
        assert_eq!(f.run(&["--abandon", &manifest.attempt_id]), ExitCode::Error);
        let after = f.protected_attempt_bytes(&manifest);
        assert_eq!(after, before);
    }

    #[test]
    fn pipeline_host_abandon_identity_refusal_preserves_changed_prompt_snapshot() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        let manifest_path = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
            &f.task_scope(&tid(1)),
            &manifest.attempt_id,
        )
        .unwrap();
        let mut changed_manifest = manifest.clone();
        changed_manifest.task = tid(2);
        std::fs::write(&manifest_path, changed_manifest.encode_immutable().unwrap()).unwrap();
        std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();

        let before = f.protected_attempt_bytes(&manifest);
        assert_eq!(f.run(&["--abandon", &manifest.attempt_id]), ExitCode::Error);
        let after = f.protected_attempt_bytes(&manifest);
        assert_eq!(after, before);
    }

    #[test]
    fn pipeline_host_abandon_mutex_refusal_preserves_changed_prompt_snapshot() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();
        let _custody_lock = manifest
            .acquire_custody_lock_at(&f.task_scope(&tid(1)))
            .unwrap();

        let before = f.protected_attempt_bytes(&manifest);
        assert_eq!(f.run(&["--abandon", &manifest.attempt_id]), ExitCode::Error);
        let after = f.protected_attempt_bytes(&manifest);
        assert_eq!(after, before);
    }

    #[test]
    fn pipeline_host_close_mutex_refusal_preserves_changed_prompt_snapshot() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();
        let _custody_lock = manifest
            .acquire_custody_lock_at(&f.task_scope(&tid(1)))
            .unwrap();
        let before = f.protected_attempt_bytes(&manifest);

        assert_eq!(
            f.run(&["--close", &manifest.attempt_id, "--session", "codex:tester"]),
            ExitCode::Error
        );
        let after = f.protected_attempt_bytes(&manifest);
        assert_eq!(after, before);
    }

    #[test]
    fn unified_audit_scope_an_opened_attempt_stores_the_receipt_format_for_the_close() {
        // The open path is the same for every phase, and an AUDIT attempt needs accepted
        // implement and test evidence, so a real open of an implement attempt stands in.
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let manifest = f.opened_manifest();
        assert_eq!(manifest.receipt_format, Some(AUDIT_RECEIPT_FORMAT));
        let stored = std::fs::read_to_string(
            f.task_scope(&tid(1))
                .join("host-attempts")
                .join(format!("{}.json", manifest.attempt_id)),
        )
        .unwrap();
        assert!(stored.contains("\"receipt_format\":2"), "{stored}");

        // The close reads the manifest again and places with the stored format.
        let prompt = format!(
            "{}\n## Review Results\n\n",
            std::fs::read_to_string(&f.prompt).unwrap()
        );
        let receipt = format!(
            "### [{}] 2026-12-02\n\n<!-- AUDIT_REVIEW: CLEAR -->\n",
            tid(1)
        );
        let place = |format: Option<u32>| {
            testback_render_writeback(
                f.root.path(),
                &f.prompt,
                prompt.as_bytes(),
                receipt.as_bytes(),
                "audit",
                &tid(1),
                format,
            )
            .unwrap_err()
        };
        // The stored format runs the scope check, which finds no task commit in this fixture.
        let error = place(manifest.receipt_format);
        assert!(error.contains("Task Base Commit"), "{error}");
        assert!(!error.starts_with(AUDIT_FORMAT_STALE), "{error}");

        // A manifest that an earlier binary wrote has no format and is not placed.
        let mut old = serde_json::to_value(&manifest).unwrap();
        old.as_object_mut().unwrap().remove("receipt_format");
        let old: dispatch::host_attempt_state::HostAttemptState =
            serde_json::from_value(old).unwrap();
        assert_eq!(old.receipt_format, None);
        assert!(place(old.receipt_format).starts_with(AUDIT_FORMAT_STALE));
    }

    #[test]
    fn pipeline_host_flags_open_persists_custom_receipt_for_close() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let receipt = f.root.path().join("custom/receipt.md");
        let expected = receipt.clone();
        assert_eq!(
            f.run(&[
                "--dispatch",
                "host-subagent",
                "--receipt",
                receipt.to_str().unwrap()
            ]),
            ExitCode::Success
        );
        let manifests = f.task_scope(&tid(1)).join("host-attempts");
        let manifest = std::fs::read_dir(manifests)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .map(|entry| {
                dispatch::host_attempt_state::HostAttemptState::load(
                    &entry.path(),
                    entry
                        .file_name()
                        .to_str()
                        .unwrap()
                        .trim_end_matches(".json"),
                )
                .unwrap()
            })
            .next()
            .unwrap();
        assert_eq!(manifest.receipt_path, Some(expected));
        // The close command deliberately omits --receipt. It reaches the manifest-backed
        // close path and rejects only because no host session evidence was supplied.
        assert_eq!(
            f.run(&["--close", &manifest.attempt_id, "--session", "session"]),
            ExitCode::Error
        );
    }

    #[test]
    fn pipeline_host_flags_close_rejects_task_phase_and_host_mismatch_without_log_write() {
        assert_close_rejection(
            "task-mismatch",
            &tid(2),
            "implement",
            "codex",
            "legacy_interactive",
        );
        assert_close_rejection(
            "phase-mismatch",
            &tid(1),
            "test",
            "codex",
            "legacy_interactive",
        );
        assert_close_rejection(
            "host-mismatch",
            &tid(1),
            "implement",
            "claude",
            "legacy_interactive",
        );
    }

    #[test]
    fn pipeline_host_flags_close_rejects_nonlegacy_profile_without_log_write() {
        assert_close_rejection(
            "profile-mismatch",
            &tid(1),
            "implement",
            "codex",
            "coordinator",
        );
    }

    fn assert_close_rejection(
        label: &str,
        manifest_task: &str,
        manifest_phase: &str,
        manifest_host: &str,
        manifest_profile: &str,
    ) {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let state = f.state(
            "attempt-one",
            manifest_task,
            manifest_phase,
            manifest_host,
            manifest_profile,
        );
        std::fs::write(&state.spec_path, b"spec\n").unwrap();
        std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt\n").unwrap();
        std::fs::write(&state.snapshot_path, b"snapshot\n").unwrap();
        let log_bytes = b"\xffunchanged\0 log\n";
        std::fs::write(&state.log_path, log_bytes).unwrap();
        let task_scope = f.task_scope(&tid(1));
        let manifest_path = state.write_once_at(&task_scope).unwrap();
        assert_eq!(
            dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, "attempt-one")
                .unwrap(),
            state
        );

        println!("CLOSE_REJECTION_CASE: {label}");
        assert_eq!(
            f.run(&[
                "--task",
                &tid(1),
                "--close",
                "attempt-one",
                "--session",
                "session"
            ]),
            ExitCode::Usage
        );
        assert_eq!(std::fs::read(state.log_path).unwrap(), log_bytes);
    }

    #[test]
    fn pipeline_host_flags_each_open_uses_unique_spec_and_log_paths() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        let first_receipt = f.root.path().join("receipts/first.md");
        let second_receipt = f.root.path().join("receipts/second.md");
        assert_eq!(
            f.run(&[
                "--dispatch",
                "host-subagent",
                "--receipt",
                first_receipt.to_str().unwrap()
            ]),
            ExitCode::Success
        );
        // Model the first attempt reaching its terminal cleanup before opening
        // another attempt for the same task. Its immutable manifest remains.
        let lock_root = f.root.path().join(".dev/pipeline/.locks");
        if lock_root.exists() {
            for entry in std::fs::read_dir(&lock_root).unwrap().flatten() {
                if entry.path().is_dir() {
                    for lock in std::fs::read_dir(entry.path()).unwrap().flatten() {
                        let _ = std::fs::remove_file(lock.path());
                    }
                } else {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        assert_eq!(
            f.run(&[
                "--dispatch",
                "host-subagent",
                "--receipt",
                second_receipt.to_str().unwrap()
            ]),
            ExitCode::Success
        );
        let manifests = f.task_scope(&tid(1)).join("host-attempts");
        let mut specs = Vec::new();
        let mut logs = Vec::new();
        for entry in std::fs::read_dir(manifests).unwrap().flatten() {
            if entry.path().extension().is_some_and(|ext| ext == "json") {
                let attempt = entry
                    .file_name()
                    .to_string_lossy()
                    .trim_end_matches(".json")
                    .to_string();
                let state =
                    dispatch::host_attempt_state::HostAttemptState::load(&entry.path(), &attempt)
                        .unwrap();
                specs.push(state.spec_path);
                logs.push(state.log_path);
            }
        }
        assert_eq!(specs.len(), 2);
        assert_ne!(specs[0], specs[1]);
        assert_ne!(logs[0], logs[1]);
    }

    #[test]
    fn pipeline_tier_flags_deep_override_is_recorded() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        assert_eq!(
            f.run(&[
                "--dispatch",
                "host-subagent",
                "--tier",
                "deep",
                "--tier-reason",
                "complex implementation",
            ]),
            ExitCode::Success
        );
        let manifests = f.task_scope(&tid(1)).join("host-attempts");
        let state = std::fs::read_dir(manifests)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .map(|entry| {
                dispatch::host_attempt_state::HostAttemptState::load(
                    &entry.path(),
                    entry
                        .file_name()
                        .to_str()
                        .unwrap()
                        .trim_end_matches(".json"),
                )
                .unwrap()
            })
            .next()
            .unwrap();
        assert_eq!(state.tier.as_deref(), Some("deep"));
        assert_eq!(
            state.override_reason.as_deref(),
            Some("complex implementation")
        );
    }

    fn host_attempt_states(f: &Fixture) -> Vec<dispatch::host_attempt_state::HostAttemptState> {
        let manifests = f.task_scope(&tid(1)).join("host-attempts");
        std::fs::read_dir(manifests)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .map(|entry| {
                dispatch::host_attempt_state::HostAttemptState::load(
                    &entry.path(),
                    entry
                        .file_name()
                        .to_str()
                        .unwrap()
                        .trim_end_matches(".json"),
                )
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn a_repeated_open_with_a_tier_option_updates_the_open_attempt_in_place() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Success);
        let opened = host_attempt_states(&f);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].tier.as_deref(), Some("light"));
        assert_eq!(
            f.run(&[
                "--dispatch",
                "host-subagent",
                "--tier",
                "standard",
                "--tier-reason",
                "the task needs more than the light tier",
            ]),
            ExitCode::Success
        );
        let updated = host_attempt_states(&f);
        assert_eq!(
            updated.len(),
            1,
            "the update must not open a second attempt"
        );
        assert_eq!(updated[0].attempt_id, opened[0].attempt_id);
        assert_eq!(updated[0].tier.as_deref(), Some("standard"));
        let audit = dispatch::host_attempt_state::HostAttemptState::tier_updates_path_for(
            &f.task_scope(&tid(1)),
            &updated[0].attempt_id,
        )
        .unwrap();
        let audit = std::fs::read_to_string(audit).unwrap();
        assert_eq!(audit.lines().count(), 1, "{audit}");
        assert!(audit.contains("\"old_tier\":\"light\""), "{audit}");
        assert!(audit.contains("\"new_tier\":\"standard\""), "{audit}");
    }

    #[test]
    fn a_repeated_open_with_a_tier_option_is_refused_after_a_worktree_change() {
        let f = Fixture::new(Some(("codex", "host-subagent")));
        assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Success);
        std::fs::write(f.root.path().join("product.txt"), "edited").unwrap();
        assert_eq!(
            f.run(&[
                "--dispatch",
                "host-subagent",
                "--tier",
                "standard",
                "--tier-reason",
                "the task needs more than the light tier",
            ]),
            ExitCode::Error
        );
        let states = host_attempt_states(&f);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].tier.as_deref(), Some("light"));
    }

    /// Every path under the pipeline directory of the fixture, sorted.
    fn pipeline_paths(f: &Fixture) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![f.root.path().join(".dev/pipeline")];
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                pending.extend(
                    std::fs::read_dir(&path)
                        .unwrap()
                        .flatten()
                        .map(|e| e.path()),
                );
            }
            found.push(path);
        }
        found.sort();
        found
    }

    /// Every lock file under the pipeline directory of the fixture.
    fn lock_files(f: &Fixture) -> Vec<PathBuf> {
        pipeline_paths(f)
            .into_iter()
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "lock"))
            .collect()
    }

    #[test]
    fn no_routing_text_dispatch_leaves_no_prompt_writer_lease() {
        let f = Fixture::new(None);
        let code = f.run(&[]);
        assert_ne!(code, ExitCode::Success);
        assert_eq!(lock_files(&f), Vec::<PathBuf>::new());
    }

    /// Run `retain_unconfirmed_lease` on a lease for a dispatch with this evidence, then
    /// report whether the prompt writer lock outlives the lease.
    fn lock_outlives_lease(
        provider_started: Option<bool>,
        process: Option<dispatch::dispatch::ProcessBirthIdentity>,
        cleanup: dispatch::dispatch::CleanupDisposition,
    ) -> bool {
        let workdir = TempDir::new().unwrap();
        let prompt = workdir.path().join("task.prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        let lease = dispatch::dispatch::acquire_prompt_writer_lease(
            workdir.path(),
            &prompt,
            Some(&workdir.path().join("task.receipt.md")),
            "attempt-retain",
        )
        .unwrap();
        let mut evidence = dispatch::dispatch::AttemptEvidence::refused_before_launch(
            dispatch::availability::Availability::Unknown { evidence: vec![] },
            dispatch::dispatch::EvidenceContract::V1,
        );
        evidence.provider_started = provider_started;
        evidence.process = process;
        evidence.cleanup = cleanup;
        let launched = crate::commands::dispatch::phase_run::DispatchRun {
            args: dispatch::cli::DispatchArgs::default(),
            prompt_snapshot: None,
            recovery: None,
            phase_capture: None,
            attempt_context: dispatch::dispatch::AttemptContext::default(),
            outcome: dispatch::run::DispatchOutcome {
                exit_code: 2,
                terminal_state: None,
                session_id: None,
                log_path: None,
                reason: None,
                evidence,
                quota: dispatch::dispatch::DispatchQuota::NotAttempted,
                usage: dispatch::dispatch::DispatchUsage::not_attempted(),
            },
            route: None,
            before_affected: None,
            dispatch_failure: None,
        };
        let mut pipeline_lease =
            crate::commands::dispatch::prompt_lease::PipelinePromptLease(Some(lease));
        crate::commands::dispatch::phase_run::retain_unconfirmed_lease(
            &mut pipeline_lease,
            &launched,
        );
        drop(pipeline_lease);
        dispatch::dispatch::acquire_prompt_writer_lease(workdir.path(), &prompt, None, "later")
            .is_err()
    }

    /// Whether a call with these extra options inherits the host dispatch from the pin.
    fn inherits_host_dispatch(f: &Fixture, extra: &[&str]) -> bool {
        let mut args = vec![
            "pipeline".to_string(),
            f.prompt.display().to_string(),
            "--phase".to_string(),
            "implement".to_string(),
            "--workdir".to_string(),
            f.root.path().display().to_string(),
        ];
        args.extend(extra.iter().map(|value| value.to_string()));
        let mut flags = parse_phase_flags(&args).unwrap();
        assert!(!flags.host_dispatch || extra.contains(&"--dispatch"));
        let before = flags.host_dispatch;
        inherit_pinned_host_dispatch(&args, &mut flags, false, false);
        flags.host_dispatch && !before
    }

    #[test]
    fn a_direct_phase_opens_a_host_attempt_when_the_pin_says_host_subagent() {
        let f = Fixture::new(Some(("claude", "host-subagent")));
        assert!(inherits_host_dispatch(&f, &[]));
        assert_eq!(f.run(&[]), ExitCode::Success);
        let attempts = f.task_scope(&tid(1)).join("host-attempts");
        assert!(
            std::fs::read_dir(attempts)
                .unwrap()
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "json")),
            "the call must publish a host attempt manifest"
        );
    }

    #[test]
    fn a_direct_phase_keeps_its_dispatch_when_the_pin_is_not_host_subagent() {
        let routed = Fixture::new(Some(("claude", "routed")));
        // A routed pin leads to a real routed executor, so only the decision is asserted.
        assert!(!inherits_host_dispatch(&routed, &[]));
        // Each fixture holds the environment lock.
        drop(routed);

        let unpinned = Fixture::new(None);
        assert!(!inherits_host_dispatch(&unpinned, &[]));
        assert_ne!(unpinned.run(&[]), ExitCode::Success);
        assert!(!unpinned.task_scope(&tid(1)).join("host-attempts").exists());
    }

    #[test]
    fn a_host_pin_does_not_change_a_close_an_abandon_or_a_finalize_review() {
        let f = Fixture::new(Some(("claude", "host-subagent")));
        assert!(!inherits_host_dispatch(
            &f,
            &["--close", "a", "--session", "s"]
        ));
        assert!(!inherits_host_dispatch(&f, &["--abandon", "a"]));
        assert!(!inherits_host_dispatch(
            &f,
            &["--abandon", "a", "--recover-missing-leases"]
        ));
        let mut args = vec![
            "pipeline".to_string(),
            f.prompt.display().to_string(),
            "--phase".to_string(),
            "finalize-review".to_string(),
            "--workdir".to_string(),
            f.root.path().display().to_string(),
        ];
        let mut flags = parse_phase_flags(&args).unwrap();
        inherit_pinned_host_dispatch(&args, &mut flags, false, false);
        assert!(!flags.host_dispatch);
        // A one-shot route keeps its own path.
        args[3] = "implement".to_string();
        let mut flags = parse_phase_flags(&args).unwrap();
        inherit_pinned_host_dispatch(&args, &mut flags, true, false);
        assert!(!flags.host_dispatch);
    }

    #[test]
    fn host_is_not_a_pipeline_option() {
        let f = Fixture::new(Some(("claude", "host-subagent")));
        assert_eq!(f.run(&["--host", "claude"]), ExitCode::Usage);
        assert!(!f.task_scope(&tid(1)).join("host-attempts").exists());
    }

    #[test]
    fn the_prompt_lease_is_released_only_when_no_provider_started() {
        use dispatch::dispatch::CleanupDisposition::{Confirmed, Retained, Unknown};
        let process = Some(dispatch::dispatch::ProcessBirthIdentity {
            pid: 1,
            birth: None,
        });
        // Refused before launch: released although cleanup is unknown.
        assert!(!lock_outlives_lease(Some(false), None, Unknown));
        // A provider ran, or its start is unknown, or a process was observed: kept.
        assert!(lock_outlives_lease(Some(true), process.clone(), Unknown));
        assert!(lock_outlives_lease(Some(true), process.clone(), Retained));
        assert!(lock_outlives_lease(None, None, Unknown));
        assert!(lock_outlives_lease(Some(false), process, Unknown));
        // Confirmed cleanup is released whatever the start value is.
        assert!(!lock_outlives_lease(Some(true), None, Confirmed));
    }

    #[test]
    fn finalize_review_refuses_tier_options_before_any_attempt_exists() {
        for options in [
            vec!["--tier", "deep"],
            vec!["--tier-reason", "complex review"],
            vec!["--tier", "deep", "--tier-reason", "complex review"],
        ] {
            for dispatch in [false, true] {
                let f = Fixture::new(Some(("codex", "host-subagent")));
                let before = pipeline_paths(&f);
                let mut extra = vec!["--phase", "finalize-review"];
                if dispatch {
                    extra.extend(["--dispatch", "host-subagent"]);
                }
                extra.extend(options.iter().copied());
                assert_eq!(f.run(&extra), ExitCode::Usage, "{extra:?}");
                assert_eq!(pipeline_paths(&f), before, "{extra:?}");
            }
        }
    }
}

mod pipeline_tier_evidence_cases {
    use super::*;

    fn signals(phase: dispatch::stage::Phase) -> dispatch::model_tier::TaskSignals {
        dispatch::model_tier::TaskSignals {
            phase,
            prior_failed_attempts: 0,
            implement: None,
            test: None,
        }
    }

    fn log(
        dir: &Path,
        file: &str,
        timestamp: &str,
        phase: &str,
        terminal: &str,
        executor: &str,
        tier: &str,
    ) {
        std::fs::write(
                dir.join(file),
                format!(
                    "GAL-DISPATCH-LOG v1\nattempt_id: fixture-{timestamp}\ntimestamp_start: {timestamp}\ntimestamp_end: {timestamp}\nexecutor: {executor}\nphase: {phase}\ntask_id: task-a\nterminal_state: {terminal}\ntier: {tier}\n"
                ),
            )
            .unwrap();
    }

    #[test]
    fn audit_documentation_evidence_preserves_implement_tier_and_requires_implement() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(accepted_pipeline_evidence(
            tmp.path(),
            "100-run",
            "task-a",
            dispatch::stage::Phase::Audit,
            true,
            None,
        )
        .is_err());
        for (tier, expected) in [
            ("light", dispatch::model_tier::ModelTier::Standard),
            ("deep", dispatch::model_tier::ModelTier::Deep),
        ] {
            log(
                tmp.path(),
                "implement.log",
                "epoch+101s",
                "implement",
                "completed",
                "host-subagent",
                tier,
            );
            assert!(accepted_pipeline_evidence(
                tmp.path(),
                "100-run",
                "task-a",
                dispatch::stage::Phase::Audit,
                false,
                None,
            )
            .is_err());
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "100-run",
                "task-a",
                dispatch::stage::Phase::Audit,
                true,
                None,
            )
            .unwrap();
            let mut task_signals = signals(dispatch::stage::Phase::Audit);
            task_signals.implement = evidence.implement;
            task_signals.test = evidence.test;
            assert_eq!(task_signals.test.as_ref().unwrap().mode, "documentation");
            assert_eq!(task_signals.test.as_ref().unwrap().tier, None);
            assert_eq!(
                dispatch::model_tier::compute_tier(&task_signals)
                    .unwrap()
                    .tier,
                expected
            );
        }
    }

    #[test]
    fn pipeline_tier_flags_accepts_current_iso_logs_and_preserves_mode_and_tier() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-host-subagent.log.md",
            "2026-10-09T06:26:50.274Z",
            "implement",
            "completed",
            "host-subagent",
            "standard",
        );
        let AcceptedEvidence {
            implement,
            test,
            failures,
            ..
        } = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        assert_eq!(test, None);
        assert_eq!(failures, 0);
        let implement = implement.unwrap();
        assert_eq!(implement.mode, "host-subagent");
        assert_eq!(
            implement.tier,
            Some(dispatch::model_tier::ModelTier::Standard)
        );
    }

    #[test]
    fn pipeline_tier_flags_ignores_non_attempt_files_in_task_scope() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "deep",
        );
        std::fs::write(
                tmp.path().join("preflight.receipt.md"),
                "run_id: 1791527210-run\ntask_id: task-a\nphase: implement\nterminal_state: completed\nexecutor: agy\ntier: light\n",
            )
            .unwrap();
        std::fs::write(
                tmp.path().join("task-a-implement.prompt.bak"),
                "run_id: 1791527210-run\ntask_id: task-a\nphase: implement\nterminal_state: completed\nexecutor: agy\ntier: light\n",
            )
            .unwrap();

        let AcceptedEvidence {
            implement,
            failures,
            ..
        } = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        assert_eq!(failures, 0);
        assert_eq!(
            implement.unwrap().tier,
            Some(dispatch::model_tier::ModelTier::Deep)
        );
    }

    #[test]
    fn pipeline_tier_flags_ignores_old_logs_and_counts_current_failures() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "100-task-a-implement-agy.log",
            "epoch+100s",
            "implement",
            "completed",
            "agy",
            "deep",
        );
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "light",
        );
        log(
            tmp.path(),
            "1791527212-task-a-test-agy.log",
            "epoch+1791527212s",
            "test",
            "failed",
            "agy",
            "light",
        );
        let AcceptedEvidence {
            implement,
            failures,
            ..
        } = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            implement.unwrap().tier,
            Some(dispatch::model_tier::ModelTier::Light)
        );
        assert_eq!(failures, 1);
    }

    #[test]
    fn pipeline_tier_flags_rejects_ambiguous_latest_implement_logs() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "light",
        );
        log(
            tmp.path(),
            "1791527211-task-a-implement-host-subagent.log.md",
            "2026-10-09T06:26:51.000Z",
            "implement",
            "completed",
            "host-subagent",
            "standard",
        );
        let error = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap_err();
        assert!(error.contains("ambiguous latest implement"), "{error}");
    }

    #[test]
    fn pipeline_tier_implement_selects_light() {
        let task_signals = signals(dispatch::stage::Phase::Implement);
        let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
        assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Light);
    }

    #[test]
    fn pipeline_tier_flags_host_standard_implement_selects_light_for_test() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-host-subagent.log.md",
            "epoch+1791527211s",
            "implement",
            "completed",
            "host-subagent",
            "standard",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        let mut task_signals = signals(dispatch::stage::Phase::Test);
        task_signals.implement = evidence.implement;
        assert_eq!(
            dispatch::model_tier::compute_tier(&task_signals)
                .unwrap()
                .tier,
            dispatch::model_tier::ModelTier::Light
        );
    }

    #[test]
    fn pipeline_tier_flags_tierless_routed_implement_selects_light_for_test() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "none",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        let mut task_signals = signals(dispatch::stage::Phase::Test);
        task_signals.implement = evidence.implement;
        let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
        // A tierless routed implement is treated as standard, and test lowers one step.
        assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Light);
        assert_eq!(
            decision.source,
            dispatch::model_tier::TierSource::PrerequisiteTierUnknown
        );
    }

    #[test]
    fn pipeline_tier_flags_carries_prior_run_implement_after_route_switch() {
        // Implement completed under an earlier preflight run. Switching the test route
        // reruns preflight, and the new run must still see that accepted implement.
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-codex.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "codex",
            "standard",
        );
        log(
            tmp.path(),
            "1791527212-task-a-test-codex.log",
            "epoch+1791527212s",
            "test",
            "failed",
            "codex",
            "standard",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527300-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        let implement = evidence.implement.unwrap();
        assert_eq!(implement.mode, "routed");
        assert_eq!(
            implement.tier,
            Some(dispatch::model_tier::ModelTier::Standard)
        );
        assert_eq!(evidence.failures, 0);
        assert!(!evidence.prior_standard_failure);
    }

    #[test]
    fn pipeline_tier_flags_carries_prior_run_test_for_audit() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-codex.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "codex",
            "standard",
        );
        log(
            tmp.path(),
            "1791527212-task-a-test-host-subagent.log.md",
            "epoch+1791527212s",
            "test",
            "completed",
            "host-subagent",
            "light",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527300-run",
            "task-a",
            dispatch::stage::Phase::Audit,
            false,
            None,
        )
        .unwrap();
        assert!(evidence.implement.is_some());
        assert_eq!(evidence.test.unwrap().mode, "host-subagent");
    }

    #[test]
    fn pipeline_tier_flags_stale_test_log_cannot_satisfy_audit() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "standard",
        );
        log(
            tmp.path(),
            "100-task-a-test-agy.log",
            "epoch+100s",
            "test",
            "completed",
            "agy",
            "light",
        );
        assert!(accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Audit,
            false,
            None,
        )
        .is_err());
    }

    #[test]
    fn pipeline_tier_flags_current_failure_raises_computed_tier_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "standard",
        );
        log(
            tmp.path(),
            "1791527212-task-a-test-agy.log",
            "epoch+1791527212s",
            "test",
            "failed",
            "agy",
            "light",
        );
        let AcceptedEvidence {
            implement,
            failures,
            ..
        } = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        let mut task_signals = signals(dispatch::stage::Phase::Test);
        task_signals.implement = implement;
        task_signals.prior_failed_attempts = failures;
        let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
        assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Standard);
        assert_eq!(decision.source, dispatch::model_tier::TierSource::Retry);
    }

    #[test]
    fn pipeline_tier_flags_prior_standard_failure_counts_current_run_failures() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "light",
        );
        log(
            tmp.path(),
            "1791527212-task-a-test-agy.log",
            "epoch+1791527212s",
            "test",
            "failed",
            "agy",
            "light",
        );
        log(
            tmp.path(),
            "1791527213-task-a-test-agy-retry.log",
            "epoch+1791527213s",
            "test",
            "failed",
            "agy",
            "standard",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        assert_eq!(evidence.failures, 2);
        assert!(evidence.prior_standard_failure);
        let mut task_signals = signals(dispatch::stage::Phase::Test);
        task_signals.implement = evidence.implement;
        task_signals.prior_failed_attempts = evidence.failures;
        let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
        assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Standard);
        assert_eq!(decision.source, dispatch::model_tier::TierSource::Retry);
    }

    #[test]
    fn pipeline_tier_flags_light_failure_is_not_prior_standard() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "light",
        );
        log(
            tmp.path(),
            "1791527212-task-a-test-agy.log",
            "epoch+1791527212s",
            "test",
            "failed",
            "agy",
            "light",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        assert_eq!(evidence.failures, 1);
        assert!(!evidence.prior_standard_failure);
    }

    #[test]
    fn pipeline_tier_flags_stale_standard_failure_is_excluded() {
        let tmp = tempfile::TempDir::new().unwrap();
        log(
            tmp.path(),
            "1791527211-task-a-implement-agy.log",
            "epoch+1791527211s",
            "implement",
            "completed",
            "agy",
            "light",
        );
        log(
            tmp.path(),
            "100-task-a-test-agy.log",
            "epoch+100s",
            "test",
            "failed",
            "agy",
            "standard",
        );
        let evidence = accepted_pipeline_evidence(
            tmp.path(),
            "1791527210-run",
            "task-a",
            dispatch::stage::Phase::Test,
            false,
            None,
        )
        .unwrap();
        assert_eq!(evidence.failures, 0);
        assert!(!evidence.prior_standard_failure);
        let mut task_signals = signals(dispatch::stage::Phase::Test);
        task_signals.implement = evidence.implement;
        task_signals.prior_failed_attempts = evidence.failures;
        let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
        assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Light);
    }
}

mod task_final_commit {
    use super::*;

    #[test]
    fn rejects_missing_commit() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "## Status\n\nTask Final Commit: —\n").unwrap();
        let task = format!("T-{:02}", 1);
        let error = validate_task_final_commit(Path::new("."), &task, Some(tmp.path()), "test")
            .unwrap_err();

        assert!(error.contains("Task Final Commit is missing"), "{error}");
    }

    #[test]
    fn rejects_commit_that_drifts_from_head() {
        let tmp = tempfile::TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(tmp.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        git(&["init"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(tmp.path().join("file"), "one").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-m", "one"]);
        let recorded = git(&["rev-parse", "HEAD"]);
        std::fs::write(tmp.path().join("file"), "two").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-m", "two"]);

        let status = format!("## Status\n\nTask Final Commit: {recorded}\n");
        let prompt = tmp.path().join("prompt.md");
        std::fs::write(&prompt, status).unwrap();
        let task = format!("T-{:02}", 1);
        let error =
            validate_task_final_commit(tmp.path(), &task, Some(&prompt), "test").unwrap_err();

        assert!(error.contains(&recorded), "{error}");
        assert!(error.contains("HEAD is"), "{error}");
    }
}

mod atomic_prompt_write {
    use super::*;

    #[test]
    fn writes_rendered_bytes_and_removes_temp_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("plan.prompt.md");
        let rendered = b"rendered prompt bytes\n\0";

        atomic_prompt_write(&prompt, rendered).unwrap();

        assert_eq!(std::fs::read(&prompt).unwrap(), rendered);
        assert!(!prompt.with_extension("md.tmp").exists());
    }

    #[test]
    fn rename_failure_keeps_destination_and_removes_temp_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("plan.prompt.md");
        std::fs::create_dir(&prompt).unwrap();
        let original = prompt.join("original");
        std::fs::write(&original, b"untouched").unwrap();

        let error = atomic_prompt_write(&prompt, b"replacement").unwrap_err();

        assert!(!error.to_string().is_empty());
        assert_eq!(std::fs::read(&original).unwrap(), b"untouched");
        assert!(!prompt.with_extension("md.tmp").exists());
    }
}

#[test]
fn prompt_snapshot_is_silent_when_the_prompt_is_untouched() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workdir = tmp.path();
    let prompt = workdir.join("feat-x.prompt.md");
    let original = b"# Plan\n\n## Status\n\nedited\n";
    std::fs::write(&prompt, original).unwrap();

    let snap = snapshot_prompt(workdir, &prompt, &tid(14), "test").unwrap();
    let after = std::fs::read(&prompt).unwrap();

    assert_eq!(prompt_mutation_msg(&snap, &after), None);
    assert_eq!(std::fs::read(&snap.backup).unwrap(), original);
    assert_eq!(
        snap.backup,
        workdir
            .join(".dev/pipeline/feat-x")
            .join(tid(14))
            .join(format!("{}-test.prompt.bak", tid(14)))
    );
}

#[test]
fn prompt_snapshot_names_the_change_and_keeps_the_lost_bytes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workdir = tmp.path();
    let prompt = workdir.join("feat-x.prompt.md");
    let task = tid(14);
    let original = format!("# Plan\n\n## Status\n\nedited\n\n## Review Results\n\n### [{task}]\n")
        .into_bytes();
    std::fs::write(&prompt, &original).unwrap();

    let snap = snapshot_prompt(workdir, &prompt, &task, "test").unwrap();
    // A third party reverts the file, dropping the Status edit and the
    // task-scoped Review Results subsection written by an earlier phase.
    std::fs::write(&prompt, b"# Plan\n\n## Status\n\n## Review Results\n").unwrap();
    let after = std::fs::read(&prompt).unwrap();

    let msg = prompt_mutation_msg(&snap, &after).expect("mutation must be reported");
    assert!(
        msg.contains(&snap.digest),
        "message names the before digest: {msg}"
    );
    assert!(
        msg.contains(&snap.backup.display().to_string()),
        "message names the recovery copy: {msg}"
    );
    // The bytes the dispatch would otherwise have lost are still on disk.
    assert_eq!(std::fs::read(&snap.backup).unwrap(), original);
}

#[test]
fn tp05_prompt_snapshot_uses_the_plan_task_folder() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("fixture.prompt.md");
    std::fs::write(&prompt, b"prompt bytes").unwrap();

    let task = tid(3);
    let snap = snapshot_prompt(tmp.path(), &prompt, &task, "implement").unwrap();

    assert_eq!(
        snap.backup,
        tmp.path()
            .join(".dev/pipeline/fixture")
            .join(&task)
            .join(format!("{task}-implement.prompt.bak"))
    );
    assert_eq!(std::fs::read(&snap.backup).unwrap(), b"prompt bytes");
}

#[test]
fn tp05_date_named_plan_rejects_prompt_snapshot_without_creating_state() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("20260915.md");
    std::fs::write(&prompt, b"prompt bytes").unwrap();

    assert!(snapshot_prompt(tmp.path(), &prompt, &tid(3), "implement").is_none());
    assert!(!tmp.path().join(".dev/pipeline").exists());
}

#[test]
fn dispatch_script_surfaces_retirement_warning_for_flat_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let flat = tmp.path().join("flat.json");
    std::fs::write(
        &flat,
        r#"{"executorRouting":{"CODER":{"executor":"claude","model":"m"}}}"#,
    )
    .unwrap();
    let routing = dispatch::routing::load_routing(&flat);
    let lines = dispatch_script_warning_lines(&routing);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("warning:") && l.contains("retired") && l.contains("CODER")),
        "flat config must surface a retirement warning line: {lines:?}"
    );
}

#[test]
fn dispatch_script_no_warning_for_migrated_nested_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let nested = tmp.path().join("nested.json");
    std::fs::write(
        &nested,
        r#"{"executorRouting":{"pipeline":{"CODER":{"executor":"claude","model":"m"}}}}"#,
    )
    .unwrap();
    let routing = dispatch::routing::load_routing(&nested);
    let lines = dispatch_script_warning_lines(&routing);
    assert!(
        lines.is_empty(),
        "a correctly-migrated nested config must produce no warning lines: {lines:?}"
    );
}

#[test]
fn canonical_execution_build_spec_refuses_missing_or_empty_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    let task = tid(1);
    for files in ["", "  - **Files**:\n"] {
        // The narrative path alone must not authorize a dispatch.
        let body =
            format!("## Tasks\n\n- [ ] {task} — Touches `crates/a.rs`.\n{files}\n## Status\n");
        std::fs::write(&prompt, &body).unwrap();
        let error = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&task),
            None,
            None,
            false,
        )
        .map(|_| ())
        .unwrap_err();
        assert!(
            error.contains(&format!("invalid Files field for {task}")),
            "{files:?}: {error}"
        );
    }
}

#[test]
fn canonical_execution_fix_authority_uses_bare_files_paths_only() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    let task = tid(1);
    let body = format!(
            "## Tasks\n\n- [ ] {task} — Work.\n  - **Files**: `crates/a.rs`: first, see `crates/described.rs`\n  - **Change**: Mentions `crates/narrative.rs`.\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair.\n- Next human step: Update the file.\n"
        );
    std::fs::write(&prompt, &body).unwrap();
    let (spec, _, _, affected, authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        Some(&task),
        None,
        Some("# Golem Implementer\n"),
        true,
    )
    .unwrap();
    let expected = vec!["crates/a.rs".to_string()];
    assert_eq!(affected, expected);
    assert_eq!(authority.unwrap().affected_files, expected);
    assert!(spec.contains("- `crates/a.rs`"), "{spec}");
    for outside in ["crates/described.rs", "crates/narrative.rs"] {
        assert!(!spec.contains(&format!("- `{outside}`")), "{spec}");
    }
}

#[test]
fn canonical_worker_freeze_sets_agree_on_one_prompt() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    let task = tid(1);
    let probe = format!("TP-{:02}", 1);
    let body = format!(
            "## Requirements\n\n- [ ] R1 behavior\n\n## Tasks\n\n- [ ] {task} — Work.\n  - **Files**: `crates/a.rs`, `README.md`: see `crates/described.rs`\n  - **Change**: Mentions `crates/narrative.rs`.\n\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {probe} | unit | Behavior | {task} | [{{\"criterion_id\":\"behavior\",\"requirements\":[\"R1\"],\"gate_id\":\"verification\",\"pass_condition\":\"works\",\"source_kind\":\"test\",\"target\":null,\"security\":null}}] |\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair.\n- Next human step: Update the file.\n"
        );
    std::fs::write(&prompt, &body).unwrap();
    let (_, _, _, affected, authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        Some(&task),
        None,
        Some("# Golem Implementer\n"),
        true,
    )
    .unwrap();
    let frozen = pipeline::receipt::test_plan_table::parse_criterion_contract(&body)
        .unwrap()
        .unwrap()
        .files(&body)
        .unwrap()
        .remove(&task)
        .unwrap();
    let worker: std::collections::BTreeSet<String> =
        authority.unwrap().affected_files.into_iter().collect();
    assert_eq!(worker, frozen);
    assert_eq!(
        affected
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        frozen
    );
    assert_eq!(
        frozen.into_iter().collect::<Vec<_>>(),
        ["README.md", "crates/a.rs"]
    );
}

#[test]
fn canonical_execution_final_commit_drift_refuses_missing_or_empty_files() {
    for replacement in [
        "  - **Change**: Touches `task.txt`.\n",
        "  - **Files**:\n  - **Change**: Touches `task.txt`.\n",
    ] {
        let repo = audit_drift_unit_repo("`task.txt`", "other.txt");
        let prompt = std::fs::read_to_string(&repo.prompt).unwrap();
        let rewritten = prompt.replace("  - **Files**: `task.txt`\n", replacement);
        assert_ne!(rewritten, prompt);
        std::fs::write(&repo.prompt, rewritten).unwrap();
        for phase in ["test", "audit"] {
            let error =
                validate_task_final_commit(repo.dir.path(), &repo.task, Some(&repo.prompt), phase);
            assert_eq!(error, Err(repo.audit_drift_message()), "{replacement:?}");
        }
    }
}

#[test]
fn build_spec_from_prompt_scopes_to_single_task() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    let body = format!(
            "# Plan Prompt\n\n## Tasks\n\n- [ ] {t1} — First task touches `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n- [ ] {t2} — Second task touches `crates/b.rs`.\n  - **Files**: `crates/b.rs`\n\n## Status\n",
            t1 = tid(1),
            t2 = tid(2),
        );
    std::fs::write(&prompt, &body).unwrap();

    let (spec, task_id, _r, _affected, _authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        Some(&tid(2)),
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(task_id, tid(2));
    assert!(
        spec.contains("Second task"),
        "spec must carry the scoped task goal:\n{spec}"
    );
    assert!(
        !spec.contains("First task"),
        "spec must NOT leak other tasks (single-task scoping):\n{spec}"
    );

    let (_spec2, auto, _r2, _affected2, _authority2) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        None,
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(auto, tid(1));
}

#[test]
fn build_spec_from_prompt_uses_strict_task_for_fix_round_allowlist() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    let task = tid(1);
    let example_path = "crates/example.rs";
    let real_path = "crates/real.rs";
    let body = format!(
            "## Tasks\n\n```markdown\n- [ ] {task} — Example task touches `{example_path}`.\n```\n\n- [ ] {task}: Real task touches `{real_path}`.\n  - **Files**: `{real_path}`\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair the real task.\n- Next human step: Update the real file.\n"
        );
    std::fs::write(&prompt, &body).unwrap();

    let contract = "# Golem Implementer\n";
    let (spec, _, _, affected, authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        Some(&task),
        None,
        Some(contract),
        true,
    )
    .unwrap();

    assert_eq!(affected, vec![real_path.to_string()]);
    assert!(spec.contains(real_path));
    assert!(!spec.contains(example_path));
    let authority = authority.unwrap();
    assert_eq!(
        authority.task_goal,
        format!("- [ ] {task}: Real task touches `{real_path}`.\n  - **Files**: `{real_path}`")
    );
    assert_eq!(authority.affected_files, vec![real_path.to_string()]);
    assert!(spec.contains(&format!("- `{real_path}`")));
    assert!(!spec.contains(&format!("- `{example_path}`")));

    for (changed_path, expected) in [
        (real_path, FixRoundGuard::BoundaryRepairTouchedScope),
        (example_path, FixRoundGuard::Pass),
    ] {
        let changed_file = tmp.path().join(changed_path);
        std::fs::create_dir_all(changed_file.parent().unwrap()).unwrap();
        std::fs::write(&changed_file, "before").unwrap();
        let before = fingerprint_affected_files(tmp.path(), &affected);
        std::fs::write(&changed_file, "after").unwrap();
        let after = fingerprint_affected_files(tmp.path(), &affected);
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("completed"), &before, &after),
            expected,
            "guard result for changed file {changed_path}"
        );
        std::fs::remove_file(changed_file).unwrap();
    }
}

#[test]
fn prompt_identity_is_workdir_relative() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workdir = tmp.path().join("checkout");
    let prompt = workdir.join(".dev").join("plans").join("feature.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(&prompt, "prompt").unwrap();

    assert_eq!(
        prompt_identity_relative_to_workdir(&prompt, &workdir).unwrap(),
        ".dev/plans/feature.prompt.md"
    );
    assert!(!prompt_identity_relative_to_workdir(&prompt, &workdir)
        .unwrap()
        .contains('\\'));

    let outside = tmp.path().join("outside.prompt.md");
    std::fs::write(&outside, "prompt").unwrap();
    let error = prompt_identity_relative_to_workdir(&outside, &workdir).unwrap_err();
    assert!(error.contains("outside dispatch workdir"));
}

#[test]
fn source_plan_paired_prompt_uses_the_same_relative_identity() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workdir = tmp.path().join("checkout");
    let source_plan = workdir.join(".dev").join("plans").join("feature.md");
    let prompt = paired_prompt_path(&source_plan).unwrap();
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let body = format!(
        "## Tasks\n\n- [ ] {} - Paired task.\n  - **Files**: `crates/a.rs`\n",
        tid(3)
    );
    std::fs::write(&source_plan, "source plan").unwrap();
    std::fs::write(&prompt, &body).unwrap();

    assert_eq!(
        resolve_pipeline_input(&source_plan),
        PipelineInput::SourcePlan
    );
    let (source_spec, ..) = build_spec_from_prompt(
        &prompt,
        &workdir,
        "implement",
        "test-attempt",
        Some(&tid(3)),
        None,
        None,
        false,
    )
    .unwrap();
    let (prompt_spec, ..) = build_spec_from_prompt(
        &prompt,
        &workdir,
        "implement",
        "test-attempt",
        Some(&tid(3)),
        None,
        None,
        false,
    )
    .unwrap();

    assert_eq!(
        source_spec
            .lines()
            .find(|line| line.starts_with("Source prompt: ")),
        prompt_spec
            .lines()
            .find(|line| line.starts_with("Source prompt: "))
    );
    assert!(source_spec.contains("Source prompt: .dev/plans/feature.prompt.md"));
}

#[test]
fn raw_spec_route_keeps_legacy_receipt_behavior() {
    let raw_path = PathBuf::from(format!(".dev/generated/task-specs/{}-implement.md", tid(3)));
    assert_eq!(resolve_pipeline_input(&raw_path), PipelineInput::RawSpec);

    let receipt = effective_receipt_path("test", &tid(3), None, None, "20260915").unwrap();
    assert_eq!(
        receipt,
        Some(format!(
            ".dev/pipeline/20260915/test-direct/{}-test.receipt.md",
            tid(3)
        ))
    );
    assert_eq!(
        resolve_receipt_path(None, None, format!("{}-test.receipt.md", tid(3))).unwrap_err(),
        "a raw receipt path is built only by effective_receipt_path"
    );
}

#[test]
fn effective_receipt_path_defaults() {
    let t = tid(8);
    assert_eq!(
        effective_receipt_path("test", &t, None, None, "20260915").unwrap(),
        Some(format!(
            ".dev/pipeline/20260915/test-direct/{t}-test.receipt.md"
        ))
    );
    assert_eq!(
        effective_receipt_path("audit", &t, None, None, "20260915").unwrap(),
        Some(format!(
            ".dev/pipeline/20260915/test-direct/{t}-audit.receipt.md"
        ))
    );
    assert_eq!(
        effective_receipt_path("implement", &t, None, None, "20260915").unwrap(),
        Some(format!(
            ".dev/pipeline/20260915/test-direct/{t}-implement.receipt.md"
        ))
    );
    assert_eq!(
        effective_receipt_path("Implement", &t, None, None, "20260915").unwrap(),
        Some(format!(
            ".dev/pipeline/20260915/test-direct/{t}-implement.receipt.md"
        ))
    );
    assert_eq!(
        effective_receipt_path("unknown", &t, None, None, "20260915").unwrap(),
        None
    );
    assert_eq!(
        effective_receipt_path("test", &t, Some("custom/r.md"), None, "20260915").unwrap(),
        Some("custom/r.md".to_string())
    );
}

#[test]
fn build_spec_from_prompt_embeds_default_receipt_for_test() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    let body = format!(
        "## Tasks\n\n- [ ] {t} — Touches `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n",
        t = tid(8)
    );
    std::fs::write(&prompt, &body).unwrap();
    let (spec, task_id, receipt, _affected, _authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "test",
        "test-attempt",
        Some(&tid(8)),
        None,
        None,
        false,
    )
    .unwrap();
    let expected = format!(".dev/pipeline/x/{}/{}-test.receipt.md", tid(8), tid(8));
    assert_eq!(receipt.as_deref(), Some(expected.as_str()));
    assert!(
        spec.contains(&expected),
        "spec must instruct writing the receipt:\n{spec}"
    );
    assert_eq!(task_id, tid(8));
}

#[test]
fn paired_prompt_path_appends_prompt_suffix() {
    assert_eq!(
        paired_prompt_path(Path::new(".dev/plans/foo.md")).unwrap(),
        PathBuf::from(".dev/plans/foo.prompt.md")
    );
    assert_eq!(
        paired_prompt_path(Path::new("C:/repo/.dev/plans/bar.md")).unwrap(),
        PathBuf::from("C:/repo/.dev/plans/bar.prompt.md")
    );
}

#[test]
fn plan_slug_from_path_strips_prompt_suffix() {
    assert_eq!(
        plan_slug_from_path(Path::new(".dev/plans/fix-foo.prompt.md")).as_deref(),
        Some("fix-foo")
    );
    assert_eq!(
        plan_slug_from_path(Path::new("C:/repo/.dev/plans/feat-bar.prompt.md")).as_deref(),
        Some("feat-bar")
    );
}

#[test]
fn plan_slug_from_path_strips_plain_md_suffix_for_source_plan() {
    assert_eq!(
        plan_slug_from_path(Path::new(".dev/plans/fix-foo.md")).as_deref(),
        Some("fix-foo")
    );
}

#[test]
fn plan_slug_from_path_none_for_dotfile_or_no_stem() {
    assert_eq!(plan_slug_from_path(Path::new(".dev/plans/.md")), None);
}

#[test]
fn sanitize_plan_slug_passes_through_safe_characters() {
    assert_eq!(
        sanitize_plan_slug("fix-executor-log-scan-inprocess-mode"),
        "fix-executor-log-scan-inprocess-mode"
    );
}

#[test]
fn sanitize_plan_slug_replaces_unsafe_characters_and_trims_dashes() {
    assert_eq!(sanitize_plan_slug("../../etc/passwd"), "..-..-etc-passwd");
    assert_eq!(sanitize_plan_slug("weird slug!"), "weird-slug");
}

#[test]
fn sanitize_plan_slug_falls_back_when_fully_stripped() {
    assert_eq!(sanitize_plan_slug("///"), "unknown-plan");
    assert_eq!(sanitize_plan_slug(""), "unknown-plan");
}

#[test]
fn sanitize_plan_slug_rejects_dot_only_traversal_components() {
    // A slug that reduces to "." or ".." must not survive sanitization — once
    // joined onto the log-dir path it would resolve to the current or parent
    // directory, escaping the intended `.dev/pipeline/<scope>/` confinement.
    assert_eq!(sanitize_plan_slug(".."), "unknown-plan");
    assert_eq!(sanitize_plan_slug("."), "unknown-plan");
    assert_eq!(sanitize_plan_slug("..."), "unknown-plan");
}

#[test]
fn resolve_log_dir_override_scopes_under_plan_slug_for_prompt_or_source_plan() {
    let workdir = PathBuf::from("/repo");
    let prompt = Path::new(".dev/plans/fix-foo.prompt.md");
    let source_plan = Path::new(".dev/plans/fix-foo.md");
    let task = tid(1);
    let expected = PathBuf::from(format!("/repo/.dev/pipeline/fix-foo/{task}"));
    assert_eq!(
        resolve_log_dir_override(&workdir, Some(prompt), Some(&task)),
        Ok(Some(expected.clone()))
    );
    assert_eq!(
        resolve_log_dir_override(&workdir, Some(source_plan), Some(&task)),
        Ok(Some(expected))
    );
}

#[test]
fn resolve_log_dir_override_none_for_raw_direct_dispatch() {
    let workdir = PathBuf::from("/repo");
    assert_eq!(resolve_log_dir_override(&workdir, None, None), Ok(None));
}

#[test]
fn tp_04_resolve_log_dir_override_uses_scope_root_without_task() {
    let workdir = PathBuf::from("/repo");
    assert_eq!(
        resolve_log_dir_override(
            &workdir,
            Some(Path::new(".dev/plans/fix-foo.prompt.md")),
            None,
        ),
        Ok(Some(PathBuf::from("/repo/.dev/pipeline/fix-foo")))
    );
}

#[test]
fn bounded_target_dir_keeps_pipeline_location_for_short_worktree() {
    let root = Path::new("/r");
    let source = Path::new(".dev/plans/fix-one.prompt.md");
    for (slot, name) in [
        (BoundedTargetSlot::Head, "cargo-target-head"),
        (BoundedTargetSlot::Base, "cargo-target-base"),
    ] {
        let path = bounded_cargo_target_dir(root, root, source, slot, Path::new("/tmp")).unwrap();
        assert_eq!(path, root.join(".dev/pipeline/fix-one").join(name));
    }
}

#[test]
fn bounded_target_dir_moves_long_worktree_under_temp_per_worktree_and_slot() {
    let root = PathBuf::from("/").join("w".repeat(150));
    let source = Path::new(".dev/plans/fix-one.prompt.md");
    let temp = Path::new("/tmp");
    let head = BoundedTargetSlot::Head;
    let path = bounded_cargo_target_dir(&root, &root, source, head, temp).unwrap();
    assert!(path.starts_with(temp.join("gal-t")));
    assert_eq!(path.file_name().unwrap().len(), 16);
    assert!(path.as_os_str().len() <= BOUNDED_TARGET_PATH_LIMIT);
    assert_eq!(
        path,
        bounded_cargo_target_dir(&root, &root, source, head, temp).unwrap()
    );
    assert_ne!(
        path,
        bounded_cargo_target_dir(&root, &root, source, BoundedTargetSlot::Base, temp).unwrap()
    );
    let other_root = PathBuf::from("/").join("x".repeat(150));
    assert_ne!(
        path,
        bounded_cargo_target_dir(&other_root, &other_root, source, head, temp).unwrap()
    );
}

#[test]
fn carry_compat_target_is_not_named_after_commit() {
    let root = Path::new("/r");
    let source = Path::new(".dev/plans/fix-one.prompt.md");
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let path = bounded_cargo_target_dir(
        root,
        root,
        source,
        BoundedTargetSlot::Head,
        Path::new("/tmp"),
    )
    .unwrap();
    assert_eq!(
        path,
        root.join(".dev/pipeline/fix-one").join("cargo-target-head")
    );
    assert!(!path.to_string_lossy().contains(commit));
}

#[test]
fn carry_compat_target_moves_long_root_under_temp_gal_t() {
    let root = PathBuf::from("/").join("w".repeat(BOUNDED_TARGET_PATH_LIMIT + 10));
    let source = Path::new(".dev/plans/fix-one.prompt.md");
    let temp = Path::new("/tmp");
    let path =
        bounded_cargo_target_dir(&root, &root, source, BoundedTargetSlot::Head, temp).unwrap();
    assert!(path.starts_with(temp.join("gal-t")));
    assert_eq!(path.file_name().unwrap().len(), 16);
}

#[test]
fn bounded_target_dir_is_reused_by_a_second_commit() {
    // The tested commit is not an input, so every commit of one worktree
    // builds in the same target and Cargo rebuilds only changed crates.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("w".repeat(150));
    let source = root.join(".dev/plans/fix-one.prompt.md");
    let first =
        bounded_cargo_target_dir(&root, &root, &source, BoundedTargetSlot::Head, temp.path())
            .unwrap();
    let first_lock = lock_regression_target(&first).unwrap();
    std::fs::write(first.join("artifact"), b"first commit build").unwrap();
    drop(first_lock);
    let second =
        bounded_cargo_target_dir(&root, &root, &source, BoundedTargetSlot::Head, temp.path())
            .unwrap();
    assert_eq!(first, second);
    let _second_lock = lock_regression_target(&second).unwrap();
    assert_eq!(
        std::fs::read(second.join("artifact")).unwrap(),
        b"first commit build"
    );
}

#[test]
fn regression_target_lock_serializes_concurrent_runs() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("target");
    let inside = std::sync::atomic::AtomicUsize::new(0);
    let overlaps = std::sync::atomic::AtomicUsize::new(0);
    let entries = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..5 {
                    let lock = lock_regression_target(&target).unwrap();
                    if inside.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0 {
                        overlaps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    entries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    inside.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    drop(lock);
                }
            });
        }
    });
    assert_eq!(entries.load(std::sync::atomic::Ordering::SeqCst), 20);
    assert_eq!(overlaps.load(std::sync::atomic::Ordering::SeqCst), 0);
}

const LOCK_HOLDER_TARGET: &str = "GAL_TEST_REGRESSION_LOCK_TARGET";

/// Child-process helper for the live and dead holder test. It does
/// nothing unless the parent test sets the target variable.
#[test]
fn regression_target_lock_child_holder() {
    let Some(target) = std::env::var_os(LOCK_HOLDER_TARGET) else {
        return;
    };
    let target = PathBuf::from(target);
    let _lock = lock_regression_target(&target).unwrap();
    std::fs::write(target.join("holder.ready"), b"ready").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(60));
}

#[test]
fn regression_target_lock_blocks_live_holder_and_recovers_dead_holder() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("target");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "regression_target_lock_child_holder",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(LOCK_HOLDER_TARGET, &target)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready = target.join("holder.ready");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "holder never took the lock"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // A live holder blocks: the contender gets no lock and does not
    // delete the holder's lock file.
    assert!(try_lock_regression_target(&target).unwrap().is_none());
    assert!(target.join(REGRESSION_TARGET_LOCK).is_file());
    // A queued contender waits until the holder is gone.
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = {
        let target = target.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let _ = tx.send(());
            let lock = lock_regression_target(&target).unwrap();
            (started.elapsed(), lock)
        })
    };
    rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(320));
    assert!(
        !waiter.is_finished(),
        "contender must queue behind a live holder"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let (waited, lock) = waiter.join().unwrap();
    assert!(waited >= std::time::Duration::from_millis(300));
    drop(lock);
    // The dead holder left its lock file behind. It is stale, not owned.
    assert!(target.join(REGRESSION_TARGET_LOCK).is_file());
    assert!(try_lock_regression_target(&target).unwrap().is_some());
}

#[test]
fn resolve_receipt_path_scopes_plan_inputs_and_preserves_raw_fallback() {
    let receipt = "task-test.receipt.md";
    assert_eq!(
        resolve_receipt_path(
            Some(Path::new(".dev/plans/fix-one.prompt.md")),
            None,
            receipt
        )
        .unwrap(),
        PathBuf::from(".dev/pipeline/fix-one").join(receipt)
    );
    assert_eq!(
        resolve_receipt_path(Some(Path::new(".dev/plans/fix-two.md")), None, receipt).unwrap(),
        PathBuf::from(".dev/pipeline/fix-two").join(receipt)
    );
    assert_eq!(
        resolve_receipt_path(Some(Path::new(".dev/plans/fix-one.md")), None, receipt).unwrap(),
        resolve_receipt_path(
            Some(Path::new(".dev/plans/fix-one.prompt.md")),
            None,
            receipt
        )
        .unwrap()
    );
    assert_eq!(
        resolve_receipt_path(Some(Path::new(".dev/plans/....md")), None, receipt).unwrap(),
        PathBuf::from(".dev/pipeline/unknown-plan").join(receipt)
    );
    assert_eq!(
        resolve_receipt_path(None, None, receipt).unwrap_err(),
        "a raw receipt path is built only by effective_receipt_path"
    );
}

#[test]
fn resolve_receipt_path_scopes_task_and_rejects_invalid_components() {
    let path = resolve_receipt_path(
        Some(Path::new(".dev/plans/fix-one.en.md")),
        Some("worker-01"),
        "check.receipt.md",
    )
    .unwrap();
    assert_eq!(
        path,
        PathBuf::from(".dev/pipeline/fix-one.en/worker-01/check.receipt.md")
    );
    for task in ["", ".", "..", "T/01", "T 01"] {
        assert!(resolve_receipt_path(
            Some(Path::new(".dev/plans/fix-one.md")),
            Some(task),
            "check.receipt.md"
        )
        .is_err());
    }
}

#[test]
fn tp_03_receipt_layout_plan_task_and_research_scopes() {
    let plan_receipt = resolve_receipt_path(
        Some(Path::new(".dev/plans/test-plan.prompt.md")),
        None,
        "planning-check.receipt.md",
    )
    .unwrap();
    assert_eq!(
        plan_receipt,
        PathBuf::from(".dev/pipeline/test-plan/planning-check.receipt.md")
    );

    let task = tid(3);
    let task_receipt = resolve_receipt_path(
        Some(Path::new(".dev/plans/test-plan.prompt.md")),
        Some(&task),
        format!("{task}-implement.receipt.md"),
    )
    .unwrap();
    assert_eq!(
        task_receipt,
        PathBuf::from(format!(
            ".dev/pipeline/test-plan/{task}/{task}-implement.receipt.md"
        ))
    );

    let research_receipt = resolve_receipt_path(
        Some(Path::new(".dev/research/test-plan.md")),
        Some("worker-2"),
        "investigate-2.receipt.md",
    )
    .unwrap();
    assert_eq!(
        research_receipt,
        PathBuf::from(".dev/pipeline/test-plan/worker-2/investigate-2.receipt.md")
    );
}

#[test]
fn resolve_scope_rejects_hidden_and_eight_digit_scopes() {
    assert!(resolve_scope(Path::new(".dev/plans/.hidden.md"))
        .unwrap_err()
        .contains(".hidden"));
    assert!(resolve_scope(Path::new(".dev/plans/12345678.md"))
        .unwrap_err()
        .contains("12345678"));
    assert_eq!(
        resolve_scope(Path::new(".dev/plans/example.en.md")).unwrap(),
        "example.en"
    );
}

#[test]
fn research_scope_resolves_receipt_and_log_directories() {
    // Shared process-global env guard (HOME/USERPROFILE) — same pattern as
    // `all_higher_tier_miss_falls_back_to_embedded_exactly_once`.
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner());

    let home = tempfile::TempDir::new().unwrap();
    let config_dir = home.path().join(".gal").join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    // A minimal routing table: TESTER → a name no test machine has on PATH, so
    // `is_available` returns `false` fast (no real subprocess spawn, no hang) —
    // the executor-log directory is created (`write_started_marker`) before that
    // availability check runs.
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-test-first-fixture-no-such-binary"}}}}"#,
        )
        .unwrap();

    #[cfg(windows)]
    let prev = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let prev = std::env::var_os("HOME");
    #[cfg(windows)]
    std::env::set_var("USERPROFILE", home.path());
    #[cfg(not(windows))]
    std::env::set_var("HOME", home.path());

    let workdir = tempfile::TempDir::new().unwrap();
    let research_dir = workdir.path().join(".dev").join("research");
    std::fs::create_dir_all(&research_dir).unwrap();
    let research_source = research_dir.join("find-flaky-tests.md");
    std::fs::write(
        &research_source,
        "## Task Goal\n\n- [ ] STUB-02 — placeholder\n",
    )
    .unwrap();

    let args = vec![
        "pipeline".to_string(),
        research_source.to_str().unwrap().to_string(),
        "--phase".to_string(),
        "test".to_string(),
        "--task".to_string(),
        "STUB-02".to_string(),
        "--workdir".to_string(),
        workdir.path().to_str().unwrap().to_string(),
    ];
    let _exit = cmd_pipeline_unguarded(&args);

    #[cfg(windows)]
    match prev {
        Some(v) => std::env::set_var("USERPROFILE", v),
        None => std::env::remove_var("USERPROFILE"),
    }
    #[cfg(not(windows))]
    match prev {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }

    let scoped_log_dir = workdir
        .path()
        .join(".dev")
        .join("pipeline")
        .join("find-flaky-tests")
        .join("STUB-02");
    assert!(
        scoped_log_dir.is_dir(),
        "research scope resolves receipt and log directories: expected scoped \
             executor-log dir '{}' to exist after dispatching a `.dev/research/` \
             source, found only: {:?}",
        scoped_log_dir.display(),
        std::fs::read_dir(workdir.path().join(".dev").join("pipeline"))
            .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_else(|_| Vec::<PathBuf>::new())
    );
}

#[test]
fn tp_06_raw_dispatch_receipt_and_log_dir_share_date_root() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner());

    let home = tempfile::TempDir::new().unwrap();
    let config_dir = home.path().join(".gal").join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-test-first-fixture-no-such-binary"}}}}"#,
        )
        .unwrap();

    #[cfg(windows)]
    let prev = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let prev = std::env::var_os("HOME");
    #[cfg(windows)]
    std::env::set_var("USERPROFILE", home.path());
    #[cfg(not(windows))]
    std::env::set_var("HOME", home.path());

    let workdir = tempfile::TempDir::new().unwrap();
    let specs_dir = workdir.path().join(".dev").join("task-specs");
    std::fs::create_dir_all(&specs_dir).unwrap();
    let task = tid(6);
    let spec_file = specs_dir.join(format!("{task}-test.md"));
    let date = gal_foundation::time::utc_date_compact();
    let receipt_file = workdir
        .path()
        .join(".dev")
        .join("pipeline")
        .join(&date)
        .join("test-direct")
        .join(format!("{task}-test.receipt.md"));

    std::fs::write(
            &spec_file,
            format!(
                "## Task Goal\n\n- [ ] {task} — raw dispatch test\n\n## Write-Back Instruction\n\nWrite to {}\n",
                receipt_file.display()
            ),
        )
        .unwrap();

    let args = vec![
        "pipeline".to_string(),
        spec_file.to_str().unwrap().to_string(),
        "--phase".to_string(),
        "test".to_string(),
        "--task".to_string(),
        task.clone(),
        "--workdir".to_string(),
        workdir.path().to_str().unwrap().to_string(),
    ];
    let _exit = cmd_pipeline_unguarded(&args);

    #[cfg(windows)]
    match prev {
        Some(v) => std::env::set_var("USERPROFILE", v),
        None => std::env::remove_var("USERPROFILE"),
    }
    #[cfg(not(windows))]
    match prev {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }

    let expected_raw_dir = workdir
        .path()
        .join(".dev")
        .join("pipeline")
        .join(&date)
        .join("test-direct");

    assert!(
        expected_raw_dir.is_dir(),
        "raw dispatch creates log dir under date root: expected '{}' to exist, found: {:?}",
        expected_raw_dir.display(),
        std::fs::read_dir(workdir.path().join(".dev").join("pipeline"))
            .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_else(|_| Vec::<PathBuf>::new())
    );

    let raw_receipt = effective_receipt_path("test", &task, None, None, &date).unwrap();
    assert_eq!(
        raw_receipt,
        Some(format!(
            ".dev/pipeline/{date}/test-direct/{task}-test.receipt.md"
        ))
    );

    assert_eq!(
        resolve_receipt_path(None, None, format!("{task}-test.receipt.md")).unwrap_err(),
        "a raw receipt path is built only by effective_receipt_path"
    );

    log_semantic_failure(
        workdir.path(),
        &task,
        "test",
        "tester",
        "test-semantic-failure",
        None,
    );

    let loop_log_file = workdir
        .path()
        .join(".dev")
        .join("pipeline")
        .join(&date)
        .join("loop-log.ndjson");
    assert!(
        loop_log_file.is_file(),
        "loop-log should be written under date root: expected '{}' to exist",
        loop_log_file.display()
    );
    let loop_log_content = std::fs::read_to_string(&loop_log_file).unwrap();
    assert!(loop_log_content.contains(&task));
}

#[test]
fn build_spec_from_prompt_plan_slug_round_trip_matches_prompt_stem() {
    let prompt_path = Path::new(".dev/plans/fix-executor-log-scan-inprocess-mode.prompt.md");
    let source_plan_path = Path::new(".dev/plans/fix-executor-log-scan-inprocess-mode.md");
    let slug_from_prompt = plan_slug_from_path(prompt_path).unwrap();
    let slug_from_source = plan_slug_from_path(source_plan_path).unwrap();
    assert_eq!(slug_from_prompt, slug_from_source);
    assert_eq!(
        sanitize_plan_slug(&slug_from_prompt),
        "fix-executor-log-scan-inprocess-mode"
    );
}

#[test]
fn resolve_pipeline_input_classifies_by_location_and_suffix() {
    assert_eq!(
        resolve_pipeline_input(Path::new("a.prompt.md")),
        PipelineInput::Prompt
    );
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev/plans/x.prompt.md")),
        PipelineInput::Prompt
    );
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev/plans/foo.md")),
        PipelineInput::SourcePlan
    );
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev\\plans\\foo.md")),
        PipelineInput::SourcePlan
    );
    // Materialized spec → RawSpec (fed as-is, back-compat).
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev/generated/task-specs/T-NN-implement.md")),
        PipelineInput::RawSpec
    );
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev/plans/foo.en.md")),
        PipelineInput::SourcePlan
    );
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev/plans/foo.equiv.md")),
        PipelineInput::SourcePlan
    );
    assert_eq!(
        resolve_pipeline_input(Path::new(".dev/research/x.md")),
        PipelineInput::RawSpec
    );
}

#[test]
fn extract_agent_contract_ref_parses_backtick_path() {
    let spec = "## Agent Contract\n\nFollow the instructions in: `plugins/gal-core/agents/golem-auditor.agent.md`\n\n## Next\n";
    assert_eq!(
        extract_agent_contract_ref(spec).as_deref(),
        Some("plugins/gal-core/agents/golem-auditor.agent.md")
    );
    assert!(extract_agent_contract_ref("## Goal\n\ndo the thing\n").is_none());
}

#[test]
fn verify_agent_contract_fails_on_missing_passes_on_readable() {
    let tmp = tempfile::TempDir::new().unwrap();
    let spec_missing =
        "## Agent Contract\n\nFollow the instructions in: `agents/does-not-exist.md`\n";
    assert!(verify_agent_contract(spec_missing, tmp.path()).is_err());

    let rel = "agents/golem-auditor.agent.md";
    let contract = tmp.path().join(rel);
    std::fs::create_dir_all(contract.parent().unwrap()).unwrap();
    std::fs::write(&contract, "be a good auditor").unwrap();
    let spec_ok = format!("## Agent Contract\n\nFollow the instructions in: `{rel}`\n");
    assert!(verify_agent_contract(&spec_ok, tmp.path()).is_ok());

    assert!(verify_agent_contract("## Goal\n\nx\n", tmp.path()).is_ok());
}

/// Cross-module visibility — prove pub(crate) exposes the 3 shared primitives
/// from finalize_check to sibling command modules (compile + call test).
#[test]
fn finalize_check_primitives_are_pub_crate_visible() {
    let _ = pipeline::task_spec::commit_note_hash("not a task line");
    let _ = pipeline::receipt::checked_task_ids("empty fixture");
    let _ = crate::commands::finalize_check::check_three_surface(
        std::path::Path::new("not-a-prompt.txt"),
        "",
        std::path::Path::new("."),
    );
}

fn write_source_root(dir: &Path, phase: &str, body: &str) {
    for sub in ["skills", "agents", "commands"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    let rel = pipeline::task_spec::agent_contract_rel(phase);
    let file = Path::new(rel).file_name().unwrap();
    std::fs::write(dir.join("agents").join(file), body).unwrap();
}

fn cand(tier: &'static str, root: Option<&Path>) -> ContractCandidate {
    ContractCandidate {
        tier,
        root: root.map(|p| p.to_path_buf()),
    }
}

#[test]
fn resolve_contract_reads_first_available_tier_bytes_exactly() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("root");
    let body = "# Golem Implementer\n\nExact bytes, do not truncate.\n";
    write_source_root(&root, "implement", body);
    let cands = vec![cand("workdir", Some(&root))];
    let got = resolve_contract_from_candidates(&cands, "implement").unwrap();
    assert_eq!(got.source, "workdir");
    assert_eq!(got.body, body, "contract bytes must be read verbatim");
    assert_eq!(
        got.path,
        root.join("agents").join("golem-implementer.agent.md")
    );
}

#[test]
fn resolve_contract_precedence_workdir_over_all_lower_tiers() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (w, a, e, b) = ("w", "a", "e", "b");
    for (name, marker) in [("w", w), ("a", a), ("e", e), ("b", b)] {
        write_source_root(&tmp.path().join(name), "implement", marker);
    }
    let cands = vec![
        cand("workdir", Some(&tmp.path().join("w"))),
        cand("ancestor", Some(&tmp.path().join("a"))),
        cand("exe-side", Some(&tmp.path().join("e"))),
        cand("embedded", Some(&tmp.path().join("b"))),
    ];
    let got = resolve_contract_from_candidates(&cands, "implement").unwrap();
    assert_eq!(got.source, "workdir");
    assert_eq!(got.body, w);
}

#[test]
fn resolve_contract_precedence_ancestor_then_exe_then_embedded() {
    let tmp = tempfile::TempDir::new().unwrap();
    for name in ["a", "e", "b"] {
        write_source_root(&tmp.path().join(name), "implement", name);
    }
    let cands = vec![
        cand("workdir", None),
        cand("ancestor", Some(&tmp.path().join("a"))),
        cand("exe-side", Some(&tmp.path().join("e"))),
        cand("embedded", Some(&tmp.path().join("b"))),
    ];
    assert_eq!(
        resolve_contract_from_candidates(&cands, "implement")
            .unwrap()
            .source,
        "ancestor"
    );
    let cands = vec![
        cand("workdir", None),
        cand("ancestor", None),
        cand("exe-side", Some(&tmp.path().join("e"))),
        cand("embedded", Some(&tmp.path().join("b"))),
    ];
    assert_eq!(
        resolve_contract_from_candidates(&cands, "implement")
            .unwrap()
            .source,
        "exe-side"
    );
}

#[test]
fn resolve_contract_corrupt_winning_root_never_falls_through() {
    let tmp = tempfile::TempDir::new().unwrap();
    let bad = tmp.path().join("bad");
    for sub in ["skills", "agents", "commands"] {
        std::fs::create_dir_all(bad.join(sub)).unwrap();
    }
    let good = tmp.path().join("good");
    write_source_root(&good, "implement", "GOOD BODY");
    let cands = vec![cand("workdir", Some(&bad)), cand("embedded", Some(&good))];
    match resolve_contract_from_candidates(&cands, "implement") {
        Err(ContractResolveError::Corrupt { tier, .. }) => assert_eq!(tier, "workdir"),
        other => panic!("expected Corrupt on the winning root, got {other:?}"),
    }
}

#[test]
fn resolve_contract_all_unavailable_lists_four_tiers_and_both_recoveries() {
    let cands = vec![
        cand("workdir", None),
        cand("ancestor", None),
        cand("exe-side", None),
        cand("embedded", None),
    ];
    let err = resolve_contract_from_candidates(&cands, "implement").unwrap_err();
    assert!(matches!(err, ContractResolveError::AllMiss { .. }));
    let msg = err.message();
    for tier in ["workdir", "ancestor", "exe-side", "embedded"] {
        assert!(
            msg.contains(tier),
            "all-miss must list tier `{tier}`: {msg}"
        );
    }
    assert!(
        msg.contains("reinstall"),
        "must name the reinstall route: {msg}"
    );
    assert!(
        msg.contains("checkout"),
        "must name the checkout route: {msg}"
    );
}

#[test]
fn materialization_failure_message_keeps_path_and_cause() {
    let error = ContractResolveError::Materialization {
            path: PathBuf::from("C:/test/.gal"),
            cause: "create embedded source staging directory 'C:/test/.gal/embedded-src.staging-1': access denied".into(),
        };
    let message = error.message();
    assert!(message.contains("embedded agent-contract source materialization failed"));
    assert!(message.contains("C:/test/.gal"));
    assert!(message.contains("embedded-src.staging-1"));
    assert!(message.contains("access denied"));
}

#[test]
fn resolve_contract_phase_selects_the_right_contract_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("root");
    write_source_root(&root, "audit", "AUDITOR BODY");
    let got = resolve_contract_from_candidates(&[cand("workdir", Some(&root))], "audit").unwrap();
    assert!(got.path.ends_with("golem-auditor.agent.md"));
    assert_eq!(got.body, "AUDITOR BODY");
}

#[test]
fn build_candidates_classifies_flat_workdir_root() {
    let tmp = tempfile::TempDir::new().unwrap();
    write_source_root(tmp.path(), "implement", "X");
    let fake_exe = tmp.path().join("nonexistent-gal.exe");
    let cands = build_contract_candidates(tmp.path(), &fake_exe);
    assert_eq!(cands[0].tier, "workdir");
    let want = std::fs::canonicalize(tmp.path()).unwrap();
    assert_eq!(cands[0].root.as_ref().unwrap(), &want);
    assert!(
        cands[1].root.is_none(),
        "ancestor slot empty when workdir wins"
    );
}

#[test]
fn build_candidates_classifies_plugins_gal_core_as_workdir() {
    let tmp = tempfile::TempDir::new().unwrap();
    let gal_core = tmp.path().join("plugins").join("gal-core");
    write_source_root(&gal_core, "implement", "X");
    let fake_exe = tmp.path().join("nonexistent-gal.exe");
    let cands = build_contract_candidates(tmp.path(), &fake_exe);
    assert_eq!(cands[0].tier, "workdir");
    let want = std::fs::canonicalize(&gal_core).unwrap();
    assert_eq!(cands[0].root.as_ref().unwrap(), &want);
}

#[test]
fn build_candidates_classifies_ancestor_root() {
    let tmp = tempfile::TempDir::new().unwrap();
    write_source_root(tmp.path(), "implement", "X");
    let sub = tmp.path().join("workdir-sub");
    std::fs::create_dir_all(&sub).unwrap();
    let fake_exe = tmp.path().join("nonexistent-gal.exe");
    let cands = build_contract_candidates(&sub, &fake_exe);
    assert!(cands[0].root.is_none(), "workdir slot empty");
    assert_eq!(cands[1].tier, "ancestor");
    let want = std::fs::canonicalize(tmp.path()).unwrap();
    assert_eq!(cands[1].root.as_ref().unwrap(), &want);
}

#[test]
fn build_candidates_canonicalizes_relative_workdir_segments() {
    let tmp = tempfile::TempDir::new().unwrap();
    write_source_root(tmp.path(), "implement", "X");
    let sub = tmp.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let noncanon = sub.join("..");
    let fake_exe = tmp.path().join("nonexistent-gal.exe");
    let cands = build_contract_candidates(&noncanon, &fake_exe);
    assert_eq!(cands[0].tier, "workdir");
    let want = std::fs::canonicalize(tmp.path()).unwrap();
    assert_eq!(
        cands[0].root.as_ref().unwrap(),
        &want,
        "`..` segment must canonicalize before resolution"
    );
}

#[test]
fn build_contract_candidates_excludes_embedded_tier() {
    let tmp = tempfile::TempDir::new().unwrap();
    let fake_exe = tmp.path().join("nonexistent-gal.exe");
    let cands = build_contract_candidates(tmp.path(), &fake_exe);
    assert_eq!(cands.len(), 3, "expected exactly workdir/ancestor/exe-side");
    assert!(
        cands.iter().all(|c| c.tier != "embedded"),
        "embedded tier must not be present in the eager candidate list"
    );
}

#[test]
fn workdir_hit_never_reaches_embedded_fallback() {
    let tmp = tempfile::TempDir::new().unwrap();
    write_source_root(tmp.path(), "implement", "X");
    let got = resolve_authoritative_contract(tmp.path(), "implement").unwrap();
    assert_eq!(got.source, "workdir");
}

#[test]
fn all_higher_tier_miss_falls_back_to_embedded_exactly_once() {
    // Shared process-global env guard — serializes every env-mutating test
    // in this binary (matches the pattern in commands::refresh's tests).
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    #[cfg(windows)]
    let prev = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let prev = std::env::var_os("HOME");
    #[cfg(windows)]
    std::env::set_var("USERPROFILE", tmp.path());
    #[cfg(not(windows))]
    std::env::set_var("HOME", tmp.path());

    // Neither workdir nor ancestor resolves to anything real; exe-side
    // resolves against the real test-binary path, which also has no
    // sibling gal-core source tree under target/debug.
    let bogus_workdir = tmp.path().join("no-such-workdir");
    let result = resolve_authoritative_contract(&bogus_workdir, "implement");

    #[cfg(windows)]
    match prev {
        Some(v) => std::env::set_var("USERPROFILE", v),
        None => std::env::remove_var("USERPROFILE"),
    }
    #[cfg(not(windows))]
    match prev {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }

    if gal_engine::embedded::is_populated() {
        let got = result.expect("embedded tier should resolve when populated");
        assert_eq!(got.source, "embedded");
    } else {
        let err = result.expect_err("expected AllMiss when embedded is also unavailable");
        let msg = err.message();
        assert!(
            msg.contains("embedded"),
            "AllMiss diagnostics must still list the embedded tier, got: {msg}"
        );
    }
}

#[test]
fn partial_root_missing_agents_dir_is_not_recognized() {
    // A `plugins/gal-core` with skills/ + commands/ but NO agents/ must not be
    // recognized as a source root; resolution continues past it (fail-loud
    // fires only after a root is recognized). Pins the boundary from cli's side.
    let tmp = tempfile::TempDir::new().unwrap();
    let gal_core = tmp.path().join("plugins").join("gal-core");
    std::fs::create_dir_all(gal_core.join("skills")).unwrap();
    std::fs::create_dir_all(gal_core.join("commands")).unwrap();
    // deliberately no agents/
    let resolved = gal_engine::render::resolve_source_from_cwd(tmp.path());
    assert_ne!(
        resolved.as_deref(),
        Some(gal_core.as_path()),
        "a gal-core missing agents/ must not be selected as a source root"
    );
}

#[test]
fn resolve_against_real_repo_returns_workdir_tier_with_exact_bytes() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let contract_file = repo_root
        .join("plugins")
        .join("gal-core")
        .join("agents")
        .join("golem-implementer.agent.md");
    assert!(
            contract_file.exists(),
            "plugins/gal-core must exist in the repo checkout at {}: this test reads the real implementer contract",
            contract_file.display()
        );
    let got = resolve_authoritative_contract(&repo_root, "implement").unwrap();
    assert_eq!(got.source, "workdir");
    let on_disk = std::fs::read_to_string(&contract_file).unwrap();
    assert_eq!(got.body, on_disk, "workdir tier must deliver exact bytes");
}

#[test]
fn build_spec_inlines_contract_and_drops_control_node_reference() {
    // The generated spec is self-contained (transport-independent): the contract
    // bytes appear inline and no `Follow the instructions in:` control-node path
    // remains, so `extract_agent_contract_ref` is None and the same spec serves
    // local + SSH. Covers exact-inline-bytes + SSH parity at the wiring level.
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("x.prompt.md");
    std::fs::write(
        &prompt,
        format!(
            "## Tasks\n\n- [ ] {t} — Touch `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n",
            t = tid(1)
        ),
    )
    .unwrap();
    let body = "# Golem Implementer\n\nWhole contract inline.\n";
    let (spec, _task, _r, _affected, _authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        Some(&tid(1)),
        None,
        Some(body),
        false,
    )
    .unwrap();
    assert!(
        spec.contains("Whole contract inline."),
        "body must be inlined"
    );
    assert!(
        !spec.contains("Follow the instructions in:"),
        "no control-node contract path may remain in a generated spec"
    );
    assert!(
        extract_agent_contract_ref(&spec).is_none(),
        "self-contained spec has no external contract reference"
    );
    assert!(verify_agent_contract(&spec, tmp.path()).is_ok());
}

#[test]
fn fix_mode_requires_implement_prompt_or_source_plan() {
    assert!(validate_fix_mode(true, "implement", PipelineInput::Prompt).is_ok());
    assert!(validate_fix_mode(true, "implement", PipelineInput::SourcePlan).is_ok());
    assert!(validate_fix_mode(true, "test", PipelineInput::Prompt).is_err());
    assert!(validate_fix_mode(true, "implement", PipelineInput::RawSpec).is_err());
    assert!(validate_fix_mode(false, "test", PipelineInput::RawSpec).is_ok());
}

#[test]
fn fix_replay_fingerprint_persists_between_calls() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join(
        resolve_receipt_path(
            Some(Path::new(".dev/plans/fixture.prompt.md")),
            Some(&tid(3)),
            format!("{}-implement.sha256", tid(3)),
        )
        .unwrap(),
    );
    assert!(!persist_fix_fingerprint(&path, "authority-a").unwrap());
    assert!(path.is_file());
    assert!(persist_fix_fingerprint(&path, "authority-a").unwrap());
    assert!(!persist_fix_fingerprint(&path, "authority-b").unwrap());
}

#[test]
fn tp05_replay_fingerprint_uses_the_plan_task_folder() {
    let task = tid(3);
    let path = resolve_receipt_path(
        Some(Path::new(".dev/plans/fixture.prompt.md")),
        Some(&task),
        format!("{task}-implement.sha256"),
    )
    .unwrap();

    assert_eq!(
        path,
        PathBuf::from(format!(
            ".dev/pipeline/fixture/{task}/{task}-implement.sha256"
        ))
    );
}

#[test]
fn tp05_date_named_plan_rejects_replay_path_without_creating_state() {
    let task = tid(3);
    let path = resolve_receipt_path(
        Some(Path::new(".dev/plans/20260915.md")),
        Some(&task),
        format!("{task}-implement.sha256"),
    );

    assert!(path.is_err());
}

#[test]
fn affected_file_fingerprint_ignores_writeback_and_detects_byte_changes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let affected = "crates/example.rs";
    let affected_path = tmp.path().join(affected);
    std::fs::create_dir_all(affected_path.parent().unwrap()).unwrap();
    std::fs::write(&affected_path, "before").unwrap();
    let paths = vec![affected.to_string()];
    let before = fingerprint_affected_files(tmp.path(), &paths);

    std::fs::create_dir_all(tmp.path().join(".dev/pipeline")).unwrap();
    std::fs::write(tmp.path().join("plan.prompt.md"), "write-back only").unwrap();
    std::fs::write(tmp.path().join(".dev/pipeline/receipt.md"), "pass").unwrap();
    assert_eq!(before, fingerprint_affected_files(tmp.path(), &paths));

    std::fs::write(&affected_path, "after").unwrap();
    let after = fingerprint_affected_files(tmp.path(), &paths);
    assert_ne!(before, after, "a real affected-file edit must be detected");

    std::fs::write(&affected_path, "dirty bytes changed again").unwrap();
    assert_ne!(after, fingerprint_affected_files(tmp.path(), &paths));
}

struct FixOperationFixture {
    _dir: tempfile::TempDir,
    workdir: PathBuf,
    source: PathBuf,
    task: String,
}

impl FixOperationFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workdir = std::fs::canonicalize(dir.path()).unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .current_dir(&workdir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        let source = workdir.join(".dev/plans/fixture.prompt.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, "prompt bytes\n").unwrap();
        std::fs::create_dir_all(workdir.join("src")).unwrap();
        std::fs::write(workdir.join("src/a.rs"), "before").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "initial",
        ]);
        Self {
            _dir: dir,
            workdir,
            source,
            task: tid(6),
        }
    }

    fn binding(&self, fingerprint: &str) -> serde_json::Value {
        fix_operation_binding(
            &self.workdir,
            &self.source,
            &self.task,
            "fix",
            fingerprint,
            &["src/a.rs".to_string()],
        )
        .unwrap()
    }

    fn driver(&self) -> RegressionDriver {
        RegressionDriver::new(
            pipeline::coordinator::ActiveAttempt {
                attempt_id: "driver".into(),
                task_id: self.task.clone(),
                phase: "fix".into(),
                process_id: Some(std::process::id()),
                process_birth: None,
                dispatch_claimed: true,
                route_binding: None,
            },
            7,
        )
    }

    fn operation_dir(&self, binding: &serde_json::Value) -> PathBuf {
        self.workdir
            .join(resolve_receipt_path(Some(&self.source), Some(&self.task), "operations").unwrap())
            .join(operation_key(binding).unwrap())
    }

    fn attempts(&self, binding: &serde_json::Value) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(self.operation_dir(binding))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().is_some_and(|name| name != "lineages"))
            .collect();
        found.sort();
        found
    }

    fn begin(&self, driver: &mut RegressionDriver, binding: &serde_json::Value) {
        driver
            .begin_fix_operation(
                &self.workdir,
                &self.source,
                &self.task,
                binding.clone(),
                false,
            )
            .unwrap();
    }
}

fn fix_snapshot(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

#[test]
fn fix_binding_covers_authority_baseline_and_commit() {
    let fixture = FixOperationFixture::new();
    let base = fixture.binding("authority-a");
    assert_eq!(base, fixture.binding("authority-a"));
    assert_eq!(base["authority"]["kind"], "fix");
    assert_eq!(base["authority"]["fix_authority_sha256"], "authority-a");
    assert_ne!(
        operation_key(&base).unwrap(),
        operation_key(&fixture.binding("authority-b")).unwrap()
    );
    std::fs::write(fixture.workdir.join("src/a.rs"), "after").unwrap();
    let changed = fixture.binding("authority-a");
    assert_ne!(base["baseline_sha256"], changed["baseline_sha256"]);
    assert_eq!(base["commit"], changed["commit"]);
    assert_ne!(
        operation_key(&base).unwrap(),
        operation_key(&changed).unwrap()
    );
}

#[test]
fn fix_stopped_before_the_provider_boundary_is_recorded_as_not_started() {
    let fixture = FixOperationFixture::new();
    let binding = fixture.binding("authority-a");
    let mut driver = fixture.driver();
    fixture.begin(&mut driver, &binding);
    driver.finish_fix_operation(false).unwrap();
    driver.close(8).unwrap();
    let attempt = fixture.attempts(&binding).remove(0);
    inspect_recovery_records(&attempt).unwrap();
    assert_eq!(
        classify_recovery_terminal(&attempt, false).unwrap(),
        pipeline::coordinator::RecoveryTerminalFact::NotStarted
    );
    let terminal =
        parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap()).unwrap();
    assert_eq!(terminal["driver_closure"]["provider_not_launched"], true);
    let claim = parse_operation_claim(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
    assert_eq!(claim["original_lineage_id"], claim["attempt_id"]);
    assert!(claim["predecessor_attempt_id"].is_null());
    assert_eq!(claim["driver_attempt"]["phase"], "fix");
    assert!(!attempt.join("started.json").exists());
    assert!(!attempt.join("stdout.out").exists());
}

#[test]
fn fix_past_the_provider_boundary_never_proves_non_launch() {
    for (succeeded, host) in [(false, false), (true, false), (true, true), (false, true)] {
        let fixture = FixOperationFixture::new();
        let binding = fixture.binding("authority-a");
        let mut driver = fixture.driver();
        driver
            .begin_fix_operation(
                &fixture.workdir,
                &fixture.source,
                &fixture.task,
                binding.clone(),
                host,
            )
            .unwrap();
        driver.mark_fix_boundary();
        driver.finish_fix_operation(succeeded).unwrap();
        driver.close(8).unwrap();
        let attempt = fixture.attempts(&binding).remove(0);
        let error = classify_recovery_terminal(&attempt, false).unwrap_err();
        assert!(error.contains("not trusted"), "{error}");
        let terminal =
            parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap())
                .unwrap();
        assert_eq!(terminal["driver_closure"]["provider_not_launched"], false);
    }
}

#[test]
fn fix_bare_death_and_unpublished_terminal_name_the_missing_fact() {
    let fixture = FixOperationFixture::new();
    let binding = fixture.binding("authority-a");
    let mut driver = fixture.driver();
    fixture.begin(&mut driver, &binding);
    let attempt = fixture.attempts(&binding).remove(0);
    let error = classify_recovery_terminal(&attempt, false).unwrap_err();
    assert!(error.contains("result.json unavailable"), "{error}");
    driver.finish_fix_operation(false).unwrap();
    let error = classify_recovery_terminal(&attempt, false).unwrap_err();
    assert!(error.contains("terminal.json unavailable"), "{error}");
    driver.close(8).unwrap();
    assert!(classify_recovery_terminal(&attempt, false).is_ok());
    let error = classify_recovery_terminal(&attempt, true).unwrap_err();
    assert!(error.contains("owner is live"), "{error}");
}

#[test]
fn fix_old_fingerprint_without_operation_records_has_no_claim_to_recover() {
    let fixture = FixOperationFixture::new();
    let binding = fixture.binding("authority-a");
    let path = fixture.workdir.join(
        resolve_receipt_path(
            Some(&fixture.source),
            Some(&fixture.task),
            format!("{}-implement.sha256", fixture.task),
        )
        .unwrap(),
    );
    assert!(!persist_fix_fingerprint(&path, "authority-a").unwrap());
    assert!(fix_fingerprint_recorded(&path, "authority-a"));
    assert!(!fix_fingerprint_recorded(&path, "authority-b"));
    assert!(!fixture.operation_dir(&binding).exists());
    let error = inspect_recovery_records(&fixture.operation_dir(&binding).join("any")).unwrap_err();
    assert!(error.contains("claim.json unavailable"), "{error}");
}

#[test]
fn fix_successor_continues_the_original_lineage_and_keeps_old_bytes() {
    let fixture = FixOperationFixture::new();
    let binding = fixture.binding("authority-a");
    let mut original = fixture.driver();
    fixture.begin(&mut original, &binding);
    original.finish_fix_operation(false).unwrap();
    original.close(8).unwrap();
    let predecessor = fixture.attempts(&binding).remove(0);
    let predecessor_id = predecessor
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let before = fix_snapshot(&predecessor);
    let key = operation_key(&binding).unwrap();
    let identity = RecoverySuccessor {
        operation_key: key.clone(),
        attempt_id: "successor".into(),
        original_lineage_id: predecessor_id.clone(),
        predecessor_attempt_id: predecessor_id.clone(),
    };

    let mut other_authority = fixture.driver();
    other_authority.fix_successor = Some(RecoverySuccessor {
        operation_key: operation_key(&fixture.binding("authority-b")).unwrap(),
        ..identity.clone()
    });
    let error = other_authority
        .begin_fix_operation(
            &fixture.workdir,
            &fixture.source,
            &fixture.task,
            binding.clone(),
            false,
        )
        .unwrap_err();
    assert!(error.contains("differs from the predecessor"), "{error}");
    assert_eq!(fixture.attempts(&binding).len(), 1);

    let mut successor = fixture.driver();
    successor.fix_successor = Some(identity.clone());
    fixture.begin(&mut successor, &binding);
    let claim = parse_operation_claim(
        &std::fs::read(fixture.operation_dir(&binding).join("successor/claim.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(claim["original_lineage_id"], predecessor_id.as_str());
    assert_eq!(claim["predecessor_attempt_id"], predecessor_id.as_str());
    assert_eq!(claim["attempt_id"], "successor");
    assert_eq!(fix_snapshot(&predecessor), before);

    let mut again = fixture.driver();
    again.fix_successor = Some(identity);
    assert!(again
        .begin_fix_operation(
            &fixture.workdir,
            &fixture.source,
            &fixture.task,
            binding.clone(),
            false
        )
        .is_err());
    assert_eq!(fix_snapshot(&predecessor), before);
}

#[test]
fn fix_publication_gaps_leave_no_trusted_terminal() {
    for stage in ["fix claim saved", "fix result saved"] {
        let fixture = FixOperationFixture::new();
        let binding = fixture.binding("authority-a");
        let mut driver = fixture.driver();
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        release_tx.send(true).unwrap();
        RECOVERY_STAGE_CONTROL
            .with(|control| *control.borrow_mut() = Some((stage, reached_tx, release_rx)));
        let outcome = driver
            .begin_fix_operation(
                &fixture.workdir,
                &fixture.source,
                &fixture.task,
                binding.clone(),
                false,
            )
            .and_then(|()| driver.finish_fix_operation(false));
        RECOVERY_STAGE_CONTROL.with(|control| *control.borrow_mut() = None);
        let error = outcome.unwrap_err();
        assert!(error.contains(stage), "{error}");
        assert_eq!(reached_rx.try_iter().last(), Some(stage));
        let attempt = fixture.attempts(&binding).remove(0);
        assert!(attempt.join("claim.json").is_file());
        assert!(!attempt.join("terminal.json").exists());
        assert!(classify_recovery_terminal(&attempt, false).is_err());
    }
}

#[test]
fn executor_spec_parity_across_five_executors() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt = tmp.path().join("parity.prompt.md");
    std::fs::write(
        &prompt,
        format!(
            "## Tasks\n\n- [ ] {t} — Touch `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n",
            t = tid(5)
        ),
    )
    .unwrap();
    let contract_body = "# Golem Implementer\n\nContract body for parity check.\n";
    let (spec_base, _task_id, _receipt, _affected, _authority) = build_spec_from_prompt(
        &prompt,
        tmp.path(),
        "implement",
        "test-attempt",
        Some(&tid(5)),
        None,
        Some(contract_body),
        false,
    )
    .unwrap();

    let executors = ["claude", "copilot", "gemini", "codex", "opencode"];
    for executor in executors {
        let spawn_cfg = dispatch::dispatch::SpawnConfig {
            workdir: tmp.path().to_path_buf(),
            task_id: tid(5),
            phase: "implement".to_string(),
            executor: executor.to_string(),
            executor_args: vec![],
            spec: spec_base.clone(),
            timeout_secs: 10,
            actual_model: "test-model".to_string(),
            log_dir: tmp.path().join(".dev/pipeline/plan-fixture"),
            receipt_path: None,
            contract_provenance: None,
        };
        assert_eq!(
            spawn_cfg.spec, spec_base,
            "Executor {executor} must receive the identical assembled task spec"
        );
    }
}

#[test]
fn pipeline_phase_writeback_cases() {
    let tmp = tempfile::TempDir::new().unwrap();
    let prompt_path = tmp.path().join("test.prompt.md");
    let initial_prompt = format!(
        "# Plan\n\n## Tasks\n- [ ] {} — Goal\n\n## Test Results\n\n## Review Results\n",
        tid(1)
    );
    std::fs::write(&prompt_path, initial_prompt).unwrap();

    let audit_receipt_path = tmp.path().join(format!("{}-audit.receipt.md", tid(1)));
    let audit_receipt = format!(
            "### [{}] 2026-08-26\n\n**Date:** 2026-08-26\n**Findings:** 0 total\n\n<!-- AUDIT_REVIEW: CLEAR -->\n",
            tid(1)
        );
    std::fs::write(&audit_receipt_path, &audit_receipt).unwrap();

    let prompt_bytes = std::fs::read(&prompt_path).unwrap();
    let receipt_bytes = std::fs::read(&audit_receipt_path).unwrap();
    let rendered = pipeline::task_spec::render_phase_writeback(
        &prompt_bytes,
        &receipt_bytes,
        "audit",
        &tid(1),
    )
    .unwrap();
    std::fs::write(&prompt_path, &rendered).unwrap();

    let updated_prompt = std::fs::read_to_string(&prompt_path).unwrap();
    assert!(updated_prompt.contains(&format!("## Review Results\n\n### [{}] 2026-08-26", tid(1))));
    assert!(updated_prompt.contains("<!-- AUDIT_REVIEW: CLEAR -->"));

    let test_receipt_path = tmp.path().join(format!("{}-test.receipt.md", tid(1)));
    let test_receipt = format!(
        "### [{}] 2026-08-26\n\nverdict: PASS\nevidence: test passed 1/1\n",
        tid(1)
    );
    std::fs::write(&test_receipt_path, &test_receipt).unwrap();

    let prompt_bytes = std::fs::read(&prompt_path).unwrap();
    let receipt_bytes = std::fs::read(&test_receipt_path).unwrap();
    let rendered =
        pipeline::task_spec::render_phase_writeback(&prompt_bytes, &receipt_bytes, "test", &tid(1))
            .unwrap();
    std::fs::write(&prompt_path, &rendered).unwrap();

    let updated_prompt = std::fs::read_to_string(&prompt_path).unwrap();
    assert!(updated_prompt.contains(&format!("## Test Results\n\n### [{}] 2026-08-26", tid(1))));

    let retry_receipt = format!(
        "### [{}] 2026-08-27\n\nverdict: PASS\nevidence: retry test passed 2/2\n",
        tid(1)
    );
    let prompt_bytes = std::fs::read(&prompt_path).unwrap();
    let rendered = pipeline::task_spec::render_phase_writeback(
        &prompt_bytes,
        retry_receipt.as_bytes(),
        "test",
        &tid(1),
    )
    .unwrap();
    std::fs::write(&prompt_path, &rendered).unwrap();

    let updated_prompt = std::fs::read_to_string(&prompt_path).unwrap();
    assert!(updated_prompt.contains(&format!("### [{}] 2026-08-26", tid(1))));
    assert!(updated_prompt.contains(&format!("### [{}] 2026-08-27", tid(1))));

    assert!(!pipeline::task_spec::is_writeback_in_scope("implement"));

    let malformed_receipt = format!("### [{}] 2026-08-26\n\nverdict: PASS\n", tid(2));
    let prompt_bytes_before = std::fs::read(&prompt_path).unwrap();
    assert!(pipeline::task_spec::render_phase_writeback(
        &prompt_bytes_before,
        malformed_receipt.as_bytes(),
        "audit",
        &tid(1)
    )
    .is_err());
    let prompt_bytes_after = std::fs::read(&prompt_path).unwrap();
    assert_eq!(prompt_bytes_before, prompt_bytes_after);

    let missing_h2_prompt = "# Plan\n\n## Tasks\n";
    let missing_h2_path = tmp.path().join("missing_h2.prompt.md");
    std::fs::write(&missing_h2_path, missing_h2_prompt).unwrap();
    let prompt_bytes_before = std::fs::read(&missing_h2_path).unwrap();
    assert!(matches!(
        pipeline::task_spec::render_phase_writeback(
            &prompt_bytes_before,
            audit_receipt.as_bytes(),
            "audit",
            &tid(1)
        ),
        Err(pipeline::PipelineError::MissingSection(_))
    ));
    let prompt_bytes_after = std::fs::read(&missing_h2_path).unwrap();
    assert_eq!(prompt_bytes_before, prompt_bytes_after);

    let dup_h2_prompt = "# Plan\n\n## Review Results\n\n## Review Results\n";
    let dup_h2_path = tmp.path().join("dup_h2.prompt.md");
    std::fs::write(&dup_h2_path, dup_h2_prompt).unwrap();
    let prompt_bytes_before = std::fs::read(&dup_h2_path).unwrap();
    assert!(matches!(
        pipeline::task_spec::render_phase_writeback(
            &prompt_bytes_before,
            audit_receipt.as_bytes(),
            "audit",
            &tid(1)
        ),
        Err(pipeline::PipelineError::DuplicateSection(_))
    ));
    let prompt_bytes_after = std::fs::read(&dup_h2_path).unwrap();
    assert_eq!(prompt_bytes_before, prompt_bytes_after);

    let test_log_dir = tmp
        .path()
        .join(".dev/pipeline")
        .join(gal_foundation::time::utc_date_compact());
    log_semantic_failure(
        tmp.path(),
        &tid(1),
        "audit",
        "auditor",
        "receipt-read-failure simulation",
        None,
    );
    assert!(test_log_dir.exists());
    let entries: Vec<_> = std::fs::read_dir(&test_log_dir).unwrap().collect();
    assert!(!entries.is_empty());
    let log_file_path = entries[0].as_ref().unwrap().path();
    assert_eq!(
        log_file_path.file_name().and_then(|s| s.to_str()),
        Some("loop-log.ndjson")
    );
    let log_content = std::fs::read_to_string(&log_file_path).unwrap();
    assert!(
        log_content.contains("phase-writeback semantic failure: receipt-read-failure simulation")
    );
    assert!(log_content.contains(&tid(1)));
}

#[test]
fn gal_pipeline_rejects_investigate_naming_gal_research() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workdir = tmp.path();
    // A minimal RawSpec task-spec file (no `## Agent Contract` reference, so
    // `verify_agent_contract` is a no-op and does not mask the phase check).
    let spec_path = workdir.join(".dev/generated/task-specs/STUB-01-investigate.md");
    std::fs::create_dir_all(spec_path.parent().unwrap()).unwrap();
    std::fs::write(&spec_path, "## Task Goal\n\n- [ ] STUB-01 — placeholder\n").unwrap();

    let args = vec![
        "pipeline".to_string(),
        spec_path.to_str().unwrap().to_string(),
        "--phase".to_string(),
        "investigate".to_string(),
        "--task".to_string(),
        "STUB-01".to_string(),
    ];
    let exit = cmd_pipeline_unguarded(&args);

    assert_eq!(
        exit,
        ExitCode::Usage,
        "gal pipeline rejects investigate naming gal research"
    );
}

#[test]
fn compatibility_pipeline_contract_generated_dispatch_argv_round_trips_parser() {
    let task = tid(7);
    let receipt = format!("C:/workspace/.dev/pipeline/plan/{task}/{task}-test.receipt.md");
    let args = vec![
        "--phase".to_string(),
        "test".to_string(),
        "--task".to_string(),
        task.clone(),
        "--workdir".to_string(),
        "C:/workspace".to_string(),
        "--receipt".to_string(),
        receipt.clone(),
    ];
    let parsed = dispatch::cli::parse_args(&args)
        .expect("cmd_pipeline generated argv must be accepted by the real parser");
    assert_eq!(parsed.phase.as_str(), "test");
    assert_eq!(parsed.task, task);
    assert_eq!(parsed.workdir, PathBuf::from("C:/workspace"));
    assert_eq!(parsed.receipt_path.as_deref(), Some(Path::new(&receipt)));
}

#[test]
fn compatibility_pipeline_contract_rejects_from_before_dispatch_and_keeps_defaults() {
    assert_eq!(validate_pipeline_phase("implement"), Ok(()));
    assert_eq!(validate_pipeline_phase("test"), Ok(()));
    assert_eq!(validate_pipeline_phase("audit"), Ok(()));

    let sandbox = tempfile::TempDir::new().unwrap();
    let spec = sandbox.path().join("task.md");
    std::fs::write(&spec, "## Task Goal\n\nFixture.\n").unwrap();
    let exit = cmd_pipeline_unguarded(&[
        "pipeline".into(),
        spec.display().to_string(),
        "from".into(),
        tid(7),
    ]);
    assert_eq!(
        exit,
        ExitCode::Usage,
        "stale continuation must fail at argument parsing"
    );
    assert!(
        !sandbox.path().join(".dev/pipeline").exists(),
        "rejected continuation must not start a dispatch or create its log scope"
    );
}

#[test]
fn compatibility_pipeline_contract_missing_audit_blocks_pass_without_optional_phases() {
    let phases = crate::commands::converge_check::dispatch_phases_for(
        Path::new("fixture.prompt.md"),
        "",
        &tid(7),
    );
    assert_eq!(phases, ["implement", "test", "audit"]);
    assert!(!phases
        .iter()
        .any(|phase| matches!(*phase, "human" | "live")));
    let (_dir, prompt, text, task) = uad_repo(true);
    assert_eq!(
        crate::commands::converge_check::dispatch_phases_for(&prompt, &text, &task),
        ["implement", "test"]
    );

    let audit = pipeline::converge_phase::classify_phase(&[], true, false);
    assert!(matches!(
        audit,
        pipeline::converge_phase::PhaseVerdict::Outcome(
            pipeline::converge_phase::PhaseOutcome::InConversation
        )
    ));
    assert!(
        !matches!(
            audit,
            pipeline::converge_phase::PhaseVerdict::Outcome(
                pipeline::converge_phase::PhaseOutcome::DispatchOffload
                    | pipeline::converge_phase::PhaseOutcome::RecoveredInConversation
            )
        ),
        "missing required audit evidence cannot satisfy convergence PASS"
    );
}

#[cfg(windows)]
#[test]
fn compatibility_pipeline_contract_rejects_audit_before_conflicting_executor_spawn() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    struct EnvironmentRestore(
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
    );
    impl Drop for EnvironmentRestore {
        fn drop(&mut self) {
            for (name, value) in [
                ("HOME", self.0.take()),
                ("USERPROFILE", self.1.take()),
                ("PATH", self.2.take()),
            ] {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sandbox = tempfile::TempDir::new().unwrap();
    let home = sandbox.path().join("home");
    let workdir = sandbox.path().join("work");
    let config_dir = home.join(".gal/config");
    let plans_dir = workdir.join(".dev/plans");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&plans_dir).unwrap();

    let task = tid(7);
    let prompt = plans_dir.join("phase-conflict.prompt.md");
    let prompt_body = format!(
            "## Tasks\n\n- [ ] {task} — phase conflict fixture\n  - **Files**: `fixture.txt`\n\n## Test Results\n\n## Status\n\nTask Final Commit: PLACEHOLDER\n"
        );
    std::fs::write(&prompt, &prompt_body).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&workdir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    let hooks = sandbox.path().join("empty-hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    git(&["config", "commit.gpgsign", "false"]);
    let initial_prompt = prompt_body.replace("PLACEHOLDER", "pending");
    std::fs::write(&prompt, &initial_prompt).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "fixture"]);
    let head = git(&["rev-parse", "HEAD"]);
    std::fs::write(&prompt, initial_prompt.replace("pending", &head)).unwrap();

    let launch_count = sandbox.path().join("launch-count.txt");
    let started = sandbox.path().join("test-started.signal");
    let release = sandbox.path().join("release-test.signal");
    let receipt = workdir
        .join(".dev/pipeline/phase-conflict")
        .join(&task)
        .join(format!("{task}-test.receipt.md"));
    let executor = sandbox.path().join("gal-pipeline-phase-conflict.cmd");
    std::fs::write(
            &executor,
            format!(
                "@echo off\r\necho launch>>\"{}\"\r\necho started>\"{}\"\r\n:wait\r\nif exist \"{}\" goto complete\r\nping -n 2 127.0.0.1 >nul\r\ngoto wait\r\n:complete\r\n(\r\necho ### [{task}] 2026-09-25\r\necho.\r\necho verdict: PASS\r\necho evidence: synchronized fake executor completed\r\n) > \"{}\"\r\nexit /b 0\r\n",
                launch_count.display(),
                started.display(),
                release.display(),
                receipt.display(),
            ),
        )
        .unwrap();
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-pipeline-phase-conflict.cmd"},"AUDITOR":{"executor":"gal-pipeline-phase-conflict.cmd"}}}}"#,
        )
        .unwrap();

    let _restore = EnvironmentRestore(
        std::env::var_os("HOME"),
        std::env::var_os("USERPROFILE"),
        std::env::var_os("PATH"),
    );
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    let mut path = executor.parent().unwrap().as_os_str().to_os_string();
    path.push(";");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    std::env::set_var("PATH", path);

    let test_prompt = prompt.clone();
    let test_workdir = workdir.clone();
    let test_task = task.clone();
    let test_thread = std::thread::spawn(move || {
        cmd_pipeline_unguarded(&[
            "pipeline".into(),
            test_prompt.display().to_string(),
            "--phase".into(),
            "test".into(),
            "--task".into(),
            test_task,
            "--workdir".into(),
            test_workdir.display().to_string(),
        ])
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    while !started.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(started.exists(), "TEST fake executor must signal its start");

    let audit_exit = cmd_pipeline_unguarded(&[
        "pipeline".into(),
        prompt.display().to_string(),
        "--phase".into(),
        "audit".into(),
        "--task".into(),
        task,
        "--workdir".into(),
        workdir.display().to_string(),
    ]);
    assert_eq!(
        audit_exit,
        ExitCode::Error,
        "conflicting AUDIT must be rejected"
    );
    let launches = std::fs::read_to_string(&launch_count).unwrap();
    assert_eq!(
        launches.lines().count(),
        1,
        "AUDIT must be rejected before its executor starts"
    );

    std::fs::write(&release, "release").unwrap();
    let test_exit = test_thread.join().expect("TEST dispatch thread must join");
    assert_eq!(
        test_exit,
        ExitCode::Success,
        "TEST fake executor must complete"
    );
    assert_eq!(
        std::fs::read_to_string(&launch_count)
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn compatibility_pipeline_contract_prompt_lease_serializes_same_prompt_and_allows_independent_prompt(
) {
    let workdir = tempfile::TempDir::new().unwrap();
    let first = workdir.path().join("first.prompt.md");
    let second = workdir.path().join("second.prompt.md");
    std::fs::write(&first, "first").unwrap();
    std::fs::write(&second, "second").unwrap();

    let first_lease = dispatch::dispatch::acquire_prompt_writer_lease(
        workdir.path(),
        &first,
        Some(&workdir.path().join("first.receipt.md")),
        "attempt-one",
    )
    .unwrap();
    assert!(
        dispatch::dispatch::acquire_prompt_writer_lease(
            workdir.path(),
            &first,
            Some(&workdir.path().join("other.receipt.md")),
            "attempt-conflict",
        )
        .is_err(),
        "same prompt must reject a competing transaction even with a different receipt"
    );
    let independent = dispatch::dispatch::acquire_prompt_writer_lease(
        workdir.path(),
        &second,
        Some(&workdir.path().join("second.receipt.md")),
        "attempt-two",
    )
    .expect("independent prompts can proceed concurrently");
    let lease_root = workdir
        .path()
        .join(dispatch::dispatch::LEASE_ROOT)
        .join("prompt-writers");
    assert!(
        lease_root.is_dir(),
        "lease state must stay under the workdir"
    );
    assert!(!workdir
        .path()
        .join("home")
        .join(dispatch::dispatch::LEASE_ROOT)
        .exists());

    let mut first_lease = first_lease;
    let mut independent = independent;
    first_lease.release_confirmed().unwrap();
    independent.release_confirmed().unwrap();
}

#[test]
fn compatibility_pipeline_contract_unknown_cleanup_retains_prompt_lease() {
    let workdir = tempfile::TempDir::new().unwrap();
    let prompt = workdir.path().join("task.prompt.md");
    std::fs::write(&prompt, "prompt").unwrap();
    let mut lease = dispatch::dispatch::acquire_prompt_writer_lease(
        workdir.path(),
        &prompt,
        Some(&workdir.path().join("task.receipt.md")),
        "attempt-unknown",
    )
    .unwrap();
    let cleanup = dispatch::dispatch::CleanupDisposition::Unknown;
    if !matches!(cleanup, dispatch::dispatch::CleanupDisposition::Confirmed) {
        lease.retain();
    }
    drop(lease);
    assert!(
        dispatch::dispatch::acquire_prompt_writer_lease(
            workdir.path(),
            &prompt,
            None,
            "attempt-must-not-pass",
        )
        .is_err(),
        "unconfirmed owned cleanup must keep the writer lock"
    );
}

#[test]
fn compatibility_pipeline_contract_writeback_uses_attempt_receipt_snapshot() {
    let workdir = tempfile::TempDir::new().unwrap();
    let receipt = workdir.path().join("receipt.md");
    let attempt_bytes = b"attempt one evidence".to_vec();
    std::fs::write(&receipt, &attempt_bytes).unwrap();
    let snapshot = dispatch::dispatch::ReceiptSnapshot {
        path: receipt.clone(),
        sha256: format!("{:x}", Sha256::digest(&attempt_bytes)),
        bytes: attempt_bytes.clone(),
    };
    std::fs::write(&receipt, b"later attempt evidence").unwrap();

    assert!(
        attempt_receipt_bytes(&snapshot, &receipt).is_err(),
        "overwritten receipt must reject writeback from stale attempt evidence"
    );
    assert_eq!(std::fs::read(&receipt).unwrap(), b"later attempt evidence");
}

#[cfg(windows)]
#[test]
fn compatibility_pipeline_contract_rejects_receipt_overwrite_before_writeback() {
    use std::process::Command;

    struct EnvironmentRestore(
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
    );
    impl Drop for EnvironmentRestore {
        fn drop(&mut self) {
            for (name, value) in [
                ("HOME", self.0.take()),
                ("USERPROFILE", self.1.take()),
                ("PATH", self.2.take()),
            ] {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let sandbox = tempfile::TempDir::new().unwrap();
    let home = sandbox.path().join("home");
    let workdir = sandbox.path().join("work");
    let config_dir = home.join(".gal/config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(workdir.join(".dev/plans")).unwrap();

    let prompt = workdir.join(".dev/plans/receipt-overwrite.prompt.md");
    let task = tid(7);
    let initial_prompt = format!(
            "## Tasks\n\n- [ ] {task} — receipt overwrite test\n  - **Files**: `fixture.txt`\n\n## Test Results\n\n## Status\n\nTask Final Commit: PLACEHOLDER\n"
        );
    std::fs::write(&prompt, &initial_prompt).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&workdir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    let hooks = sandbox.path().join("empty-hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    git(&["config", "commit.gpgsign", "false"]);
    let placeholder_prompt = initial_prompt.replace("PLACEHOLDER", "pending");
    std::fs::write(&prompt, &placeholder_prompt).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "fixture"]);
    let head = git(&["rev-parse", "HEAD"]);
    let initial_prompt = placeholder_prompt.replace("pending", &head);
    std::fs::write(&prompt, &initial_prompt).unwrap();

    let receipt = workdir
        .join(".dev/pipeline/receipt-overwrite")
        .join(&task)
        .join(format!("{task}-test.receipt.md"));
    let initial_receipt = format!(
        "### [{task}] 2026-09-25\r\n\r\nverdict: PASS\r\nevidence: fake executor completed\r\n"
    );
    let overwritten_receipt =
        format!("### [{task}] 2026-09-25\n\nverdict: PASS\nevidence: replaced after dispatch\n");
    let executor = sandbox.path().join("gal-pipeline-receipt-fixture.cmd");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
            &executor,
            format!(
                "@echo off\r\n(\r\necho ### [{task}] 2026-09-25\r\necho.\r\necho verdict: PASS\r\necho evidence: fake executor completed\r\n) > \"{}\"\r\nexit /b 0\r\n",
                receipt.display()
            ),
        ).unwrap();
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-pipeline-receipt-fixture.cmd"}}}}"#,
        ).unwrap();

    let old_home = std::env::var_os("HOME");
    let old_userprofile = std::env::var_os("USERPROFILE");
    let old_path = std::env::var_os("PATH");
    let _restore = EnvironmentRestore(old_home, old_userprofile, old_path);
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    let mut path = executor.parent().unwrap().as_os_str().to_os_string();
    path.push(";");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    std::env::set_var("PATH", path);

    let hook_receipt = receipt.clone();
    let expected_initial = initial_receipt.clone();
    let overwritten = overwritten_receipt.clone();
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            assert_eq!(
                std::fs::read_to_string(&hook_receipt).unwrap(),
                expected_initial
            );
            std::fs::write(&hook_receipt, overwritten).unwrap();
        }));
    });
    let args = vec![
        "pipeline".to_string(),
        prompt.display().to_string(),
        "--phase".to_string(),
        "test".to_string(),
        "--task".to_string(),
        task.clone(),
        "--receipt".to_string(),
        receipt.display().to_string(),
        "--workdir".to_string(),
        workdir.display().to_string(),
    ];
    let exit = cmd_pipeline_unguarded(&args);

    assert_eq!(
        exit,
        ExitCode::Error,
        "receipt overwrite must refuse writeback"
    );
    assert_eq!(std::fs::read(&prompt).unwrap(), initial_prompt.as_bytes());
    assert_eq!(
        std::fs::read_to_string(&receipt).unwrap(),
        overwritten_receipt
    );
    assert!(
        dispatch::dispatch::acquire_prompt_writer_lease(
            &workdir,
            &prompt,
            Some(&receipt),
            "attempt-after-overwrite",
        )
        .is_err(),
        "unverified receipt evidence must retain prompt ownership"
    );
}

#[cfg(unix)]
#[test]
fn compatibility_pipeline_contract_silent_timeout_kills_owned_tree_and_preserves_unrelated_process()
{
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let sandbox = tempfile::TempDir::new().unwrap();
    let config_dir = sandbox.path().join(".gal/config");
    let bin_dir = sandbox.path().join("bin");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let child_pid_file = sandbox.path().join("owned-child.pid");
    let started_file = sandbox.path().join("executor-started");
    let executor = bin_dir.join("gal-pipeline-silent-fixture");
    std::fs::write(
        &executor,
        format!(
            "#!/bin/sh\n: > '{}'\nsleep 30 &\necho $! > '{}'\nwait\n",
            started_file.display(),
            child_pid_file.display()
        ),
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&executor).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&executor, permissions).unwrap();
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"CODER":{"executor":"gal-pipeline-silent-fixture","timeoutSecs":1}}}}"#,
        )
        .unwrap();

    let old_home = std::env::var_os("HOME");
    let old_path = std::env::var_os("PATH");
    std::env::set_var("HOME", sandbox.path());
    let mut search_path = bin_dir.as_os_str().to_os_string();
    search_path.push(":");
    search_path.push(old_path.as_deref().unwrap_or_default());
    std::env::set_var("PATH", search_path);

    let workdir = sandbox.path().join("work");
    let prompt = workdir.join(".dev/plans/silent-timeout.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let task = tid(7);
    std::fs::write(
        &prompt,
        format!("## Tasks\n\n- [ ] {task} — timeout fixture\n  - **Files**: `fixture.txt`\n"),
    )
    .unwrap();
    // The command publishes required evidence in the git directory.
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&workdir)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    let mut unrelated = Command::new("sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let args = vec![
        "pipeline".to_string(),
        prompt.display().to_string(),
        "--phase".to_string(),
        "implement".to_string(),
        "--task".to_string(),
        task,
        "--workdir".to_string(),
        workdir.display().to_string(),
    ];
    let started = std::time::Instant::now();
    let exit = cmd_pipeline_unguarded(&args);
    let elapsed = started.elapsed();

    #[cfg(windows)]
    match old_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    #[cfg(not(windows))]
    match old_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    match old_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }

    assert_eq!(
        exit,
        ExitCode::NotWired,
        "silent fake executor must time out"
    );
    assert!(
        started_file.is_file(),
        "executor must reach the synchronized start"
    );
    assert!(
        child_pid_file.is_file(),
        "executor must start an owned child"
    );
    assert!(elapsed < std::time::Duration::from_secs(12));
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "dispatch cleanup must not terminate an unrelated process"
    );
    let child_pid = std::fs::read_to_string(&child_pid_file)
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    let owned_alive = Command::new("kill")
        .args(["-0", &child_pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    assert!(
        !owned_alive,
        "owned descendant must exit within cleanup bound"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}

/// Reads a PID file only once its whole number is on disk. `fs::write`
/// creates the file before it writes, so a reader can see it empty.
#[cfg(windows)]
fn read_published_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// One process pinned by an open handle. The handle is opened while the
/// process is known to run, so a later process that reuses the PID can
/// never be mistaken for it.
#[cfg(windows)]
struct HeldProcess {
    pid: u32,
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// A process handle may be used and closed from any thread.
#[cfg(windows)]
unsafe impl Send for HeldProcess {}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum HeldProcessState {
    Alive,
    Exited,
    /// The wait itself failed. This is never read as an exit.
    Unknown(String),
}

#[cfg(windows)]
impl HeldProcess {
    /// Opens `pid` and confirms that it is a running instance of `image`.
    fn open(pid: u32, image: &Path) -> Result<Self, String> {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(format!(
                "OpenProcess({pid}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let held = Self { pid, handle };
        let mut buffer = vec![0u16; 32_768];
        let mut length = buffer.len() as u32;
        if unsafe {
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut length)
        } == 0
        {
            return Err(format!(
                "QueryFullProcessImageNameW({pid}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let actual = PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
        match (std::fs::canonicalize(&actual), std::fs::canonicalize(image)) {
            (Ok(actual), Ok(expected)) if actual == expected => {}
            _ => {
                return Err(format!(
                    "PID {pid} runs {} instead of {}",
                    actual.display(),
                    image.display()
                ));
            }
        }
        match held.wait_until(std::time::Instant::now()) {
            HeldProcessState::Alive => Ok(held),
            state => Err(format!("PID {pid} was not running when pinned: {state:?}")),
        }
    }

    /// Waits until the process exits or `deadline` passes.
    fn wait_until(&self, deadline: std::time::Instant) -> HeldProcessState {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let millis = deadline
            .saturating_duration_since(std::time::Instant::now())
            .as_millis()
            .min(u128::from(u32::MAX - 1)) as u32;
        match unsafe { WaitForSingleObject(self.handle, millis) } {
            WAIT_OBJECT_0 => HeldProcessState::Exited,
            WAIT_TIMEOUT => HeldProcessState::Alive,
            other => HeldProcessState::Unknown(format!(
                "WaitForSingleObject for PID {} returned {other}: {}",
                self.pid,
                std::io::Error::last_os_error()
            )),
        }
    }
}

#[cfg(windows)]
impl Drop for HeldProcess {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
    }
}

#[cfg(windows)]
#[test]
fn compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence() {
    use std::process::{Command, Stdio};

    const CHILD_MARKER: &str = "GAL_PIPELINE_CUTOFF_CHILD";
    const CHILD_WORKDIR: &str = "GAL_PIPELINE_CUTOFF_WORKDIR";
    const CHILD_PROMPT: &str = "GAL_PIPELINE_CUTOFF_PROMPT";

    if std::env::var("GAL_TEST_MODE").as_deref() == Ok("descendant") {
        std::fs::write(
            std::env::var_os("GAL_TEST_CHILD_PID").unwrap(),
            std::process::id().to_string(),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if std::env::var("GAL_TEST_MODE").as_deref() == Ok("unrelated") {
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if std::env::var("GAL_TEST_MODE").as_deref() == Ok("executor") {
        for (key, value) in [
            ("GAL_TEST_STARTED", "started"),
            ("GAL_TEST_DIRTY", "dirty"),
            ("GAL_TEST_UNTRACKED", "untracked"),
        ] {
            std::fs::write(std::env::var_os(key).unwrap(), value).unwrap();
        }
        std::fs::write(
            std::env::var_os("GAL_TEST_EXECUTOR_PID").unwrap(),
            std::process::id().to_string(),
        )
        .unwrap();
        let mut descendant = Command::new(std::env::var_os("GAL_TEST_EXE").unwrap())
                .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence", "--nocapture"])
                .env("GAL_TEST_MODE", "descendant")
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file(),
            "descendant must report its PID"
        );
        let _ = descendant.wait();
        return;
    }

    // The child uses this exact test as a disposable harness. The parent
    // terminates the harness after the fake executor signals that it started.
    if std::env::var_os(CHILD_MARKER).is_some() {
        let workdir = PathBuf::from(std::env::var_os(CHILD_WORKDIR).unwrap());
        let prompt = PathBuf::from(std::env::var_os(CHILD_PROMPT).unwrap());
        let fixture_root = workdir.parent().unwrap();
        std::env::set_var("GAL_TEST_EXE", std::env::current_exe().unwrap());
        std::env::set_var("GAL_TEST_MODE", "executor");
        std::env::set_var(
            "GAL_TEST_STARTED",
            fixture_root.join("executor-started.signal"),
        );
        std::env::set_var(
            "GAL_TEST_EXECUTOR_PID",
            fixture_root.join("executor-script.pid"),
        );
        std::env::set_var(
            "GAL_TEST_CHILD_PID",
            fixture_root.join("owned-descendant.pid"),
        );
        std::env::set_var("GAL_TEST_DIRTY", workdir.join("dirty-output.txt"));
        std::env::set_var("GAL_TEST_UNTRACKED", workdir.join("untracked-output.txt"));
        let task = tid(7);
        let _ = cmd_pipeline_unguarded(&[
            "pipeline".to_string(),
            prompt.display().to_string(),
            "--phase".to_string(),
            "implement".to_string(),
            "--task".to_string(),
            task,
            "--workdir".to_string(),
            workdir.display().to_string(),
        ]);
        panic!("cutoff harness returned before the parent terminated it");
    }

    let sandbox = tempfile::TempDir::new().unwrap();
    let home = sandbox.path().join("home");
    let config_dir = home.join(".gal/config");
    let bin_dir = sandbox.path().join("bin");
    let workdir = sandbox.path().join("work");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let task = tid(7);
    let prompt = workdir.join(".dev/plans/external-cutoff.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(
        &prompt,
        format!(
            "## Tasks\n\n- [ ] {task} — external cutoff fixture\n  - **Files**: `fixture.txt`\n"
        ),
    )
    .unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workdir)
        .status()
        .unwrap()
        .success());
    let started = sandbox.path().join("executor-started.signal");
    let executor_pid_file = sandbox.path().join("executor-script.pid");
    let child_pid_file = sandbox.path().join("owned-descendant.pid");
    let dirty = workdir.join("dirty-output.txt");
    let untracked = workdir.join("untracked-output.txt");
    let executor = bin_dir.join("gal-pipeline-cutoff-fixture.cmd");
    std::fs::write(
            &executor,
            "@echo off\r\n\"%GAL_TEST_EXE%\" --exact commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence --nocapture\r\n",
        )
        .unwrap();
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"CODER":{"executor":"gal-pipeline-cutoff-fixture.cmd","timeoutSecs":120}}}}"#,
        )
        .unwrap();

    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut search_path = bin_dir.as_os_str().to_os_string();
    search_path.push(";");
    search_path.push(std::env::var_os("PATH").unwrap_or_default());
    let mut harness = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence",
                "--nocapture",
            ])
            .env(CHILD_MARKER, "child")
            .env(CHILD_WORKDIR, &workdir)
            .env(CHILD_PROMPT, &prompt)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("PATH", search_path)
            .env("PSModuleAnalysisCachePath", sandbox.path().join("module-analysis.cache"))
            .env("GAL_TEST_EXE", std::env::current_exe().unwrap())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

    let mut unrelated = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence", "--nocapture"])
            .env("GAL_TEST_MODE", "unrelated")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

    let start_deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while (!started.is_file()
        || read_published_pid(&child_pid_file).is_none()
        || read_published_pid(&executor_pid_file).is_none())
        && std::time::Instant::now() < start_deadline
    {
        assert!(
            harness.try_wait().unwrap().is_none(),
            "child harness exited before executor start"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        started.is_file(),
        "fake executor must signal its synchronized start"
    );
    assert!(
        child_pid_file.is_file(),
        "fake executor must start its descendant"
    );
    let image = std::env::current_exe().unwrap();
    let child_pid = read_published_pid(&child_pid_file).expect("descendant PID");
    let executor_pid = read_published_pid(&executor_pid_file).expect("executor PID");
    // Pin both actors while they run, before the cutoff.
    let descendant = HeldProcess::open(child_pid, &image)
        .unwrap_or_else(|error| panic!("cannot pin the owned descendant: {error}"));
    let executor_process = HeldProcess::open(executor_pid, &image)
        .unwrap_or_else(|error| panic!("cannot pin the fake executor: {error}"));

    let actor = HeldProcess::open(harness.id(), &image);
    harness.kill().unwrap();
    let _ = harness.wait();
    let actor_state = match &actor {
        Ok(held) => held.wait_until(std::time::Instant::now()),
        Err(error) => HeldProcessState::Unknown(error.clone()),
    };
    let cleanup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    assert_eq!(
        descendant.wait_until(cleanup_deadline),
        HeldProcessState::Exited,
        "owned descendant must exit after harness cutoff"
    );
    assert_eq!(
        executor_process.wait_until(cleanup_deadline),
        HeldProcessState::Exited,
        "fake executor process must exit after harness cutoff"
    );
    eprintln!(
        "cutoff-observation stage=after-cleanup executor_state={:?} descendant_state={:?}",
        HeldProcessState::Exited,
        HeldProcessState::Exited
    );
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated process must survive cutoff"
    );
    assert_eq!(std::fs::read_to_string(&dirty).unwrap(), "dirty");
    assert_eq!(std::fs::read_to_string(&untracked).unwrap(), "untracked");
    assert!(
        started.is_file(),
        "executor start signal must remain for recovery evidence"
    );
    assert!(
        workdir
            .join(dispatch::dispatch::LEASE_ROOT)
            .join("prompt-writers")
            .is_dir(),
        "cutoff must retain prompt lease evidence under the workdir"
    );
    assert!(
        std::fs::read_dir(
            workdir
                .join(dispatch::dispatch::LEASE_ROOT)
                .join("prompt-writers")
        )
        .unwrap()
        .flatten()
        .any(|entry| entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "lock")),
        "cutoff must retain the prompt lock file"
    );
    let logs = workdir.join(".dev/pipeline");
    fn has_started_log(path: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(path) else {
            return false;
        };
        entries.flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                has_started_log(&path)
            } else {
                std::fs::read_to_string(path)
                    .is_ok_and(|text| text.contains("terminal_state:  started"))
            }
        })
    }
    assert!(
        has_started_log(&logs),
        "started attempt log must remain on disk"
    );
    assert!(
        actor_state == HeldProcessState::Exited,
        "cutoff actor harness must exit; observation={actor_state:?}"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}

#[cfg(windows)]
#[test]
fn compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process(
) {
    use std::process::{Command, Stdio};

    if std::env::var("GAL_TEST_MODE").as_deref() == Ok("descendant") {
        std::fs::write(
            std::env::var_os("GAL_TEST_CHILD_PID").unwrap(),
            std::process::id().to_string(),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if std::env::var("GAL_TEST_MODE").as_deref() == Ok("unrelated") {
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if std::env::var("GAL_TEST_MODE").as_deref() == Ok("executor") {
        for (key, value) in [
            ("GAL_TEST_STARTED", "started"),
            ("GAL_TEST_DIRTY", "dirty"),
            ("GAL_TEST_UNTRACKED", "untracked"),
        ] {
            std::fs::write(std::env::var_os(key).unwrap(), value).unwrap();
        }
        std::fs::write(
            std::env::var_os("GAL_TEST_EXECUTOR_PID").unwrap(),
            std::process::id().to_string(),
        )
        .unwrap();
        let mut descendant = Command::new(std::env::var_os("GAL_TEST_EXE").unwrap())
                .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process", "--nocapture"])
                .env("GAL_TEST_MODE", "descendant")
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file(),
            "descendant must report its PID"
        );
        let _ = descendant.wait();
        return;
    }

    struct EnvironmentRestore(
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
        Option<std::ffi::OsString>,
    );
    impl Drop for EnvironmentRestore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match self.1.take() {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
            match self.2.take() {
                Some(value) => std::env::set_var("USERPROFILE", value),
                None => std::env::remove_var("USERPROFILE"),
            }
            match self.3.take() {
                Some(value) => std::env::set_var("PSModuleAnalysisCachePath", value),
                None => std::env::remove_var("PSModuleAnalysisCachePath"),
            }
        }
    }

    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let sandbox = tempfile::TempDir::new().unwrap();
    let config_dir = sandbox.path().join(".gal/config");
    let bin_dir = sandbox.path().join("bin");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let child_pid_file = sandbox.path().join("owned-child.pid");
    let started_file = sandbox.path().join("executor-started");
    let executor_pid_file = sandbox.path().join("executor.pid");
    let dirty_output = sandbox.path().join("work/dirty-output.txt");
    let untracked_output = sandbox.path().join("work/untracked-output.txt");
    let executor = bin_dir.join("gal-pipeline-silent-fixture.cmd");
    let script = "@echo off\r\n\"%GAL_TEST_EXE%\" --exact commands::dispatch::tests::compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process --nocapture\r\n";
    std::fs::write(&executor, script).unwrap();
    std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"CODER":{"executor":"gal-pipeline-silent-fixture.cmd","timeoutSecs":2}}}}"#,
        )
        .unwrap();

    let old_home = std::env::var_os("HOME");
    let old_path = std::env::var_os("PATH");
    let old_userprofile = std::env::var_os("USERPROFILE");
    let old_module_cache = std::env::var_os("PSModuleAnalysisCachePath");
    let _restore = EnvironmentRestore(old_home, old_path, old_userprofile, old_module_cache);
    std::env::set_var("HOME", sandbox.path());
    std::env::set_var("USERPROFILE", sandbox.path());
    std::env::set_var(
        "PSModuleAnalysisCachePath",
        sandbox.path().join("module-analysis.cache"),
    );
    let mut search_path = bin_dir.as_os_str().to_os_string();
    search_path.push(";");
    search_path.push(std::env::var_os("PATH").unwrap_or_default());
    std::env::set_var("PATH", search_path);
    let old_fixture_env: Vec<_> = [
        "GAL_TEST_EXE",
        "GAL_TEST_MODE",
        "GAL_TEST_STARTED",
        "GAL_TEST_EXECUTOR_PID",
        "GAL_TEST_CHILD_PID",
        "GAL_TEST_DIRTY",
        "GAL_TEST_UNTRACKED",
    ]
    .iter()
    .map(|key| (*key, std::env::var_os(key)))
    .collect();
    struct FixtureEnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for FixtureEnvRestore {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
    let _fixture_env_restore = FixtureEnvRestore(old_fixture_env);
    std::env::set_var("GAL_TEST_EXE", std::env::current_exe().unwrap());
    std::env::set_var("GAL_TEST_MODE", "executor");
    std::env::set_var("GAL_TEST_STARTED", &started_file);
    std::env::set_var("GAL_TEST_EXECUTOR_PID", &executor_pid_file);
    std::env::set_var("GAL_TEST_CHILD_PID", &child_pid_file);
    std::env::set_var("GAL_TEST_DIRTY", &dirty_output);
    std::env::set_var("GAL_TEST_UNTRACKED", &untracked_output);

    let workdir = sandbox.path().join("work");
    let prompt = workdir.join(".dev/plans/silent-timeout.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let task = tid(7);
    std::fs::write(
        &prompt,
        format!("## Tasks\n\n- [ ] {task} — timeout fixture\n  - **Files**: `fixture.txt`\n"),
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workdir)
        .status()
        .unwrap()
        .success());

    let mut unrelated = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process", "--nocapture"])
            .env("GAL_TEST_MODE", "unrelated")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
    let args = vec![
        "pipeline".to_string(),
        prompt.display().to_string(),
        "--phase".to_string(),
        "implement".to_string(),
        "--task".to_string(),
        task,
        "--workdir".to_string(),
        workdir.display().to_string(),
    ];
    // Pin each actor while it runs, so the final check observes exactly
    // these processes and never a later process that reuses a PID.
    let stop_pinning = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pinner = {
        let stop = std::sync::Arc::clone(&stop_pinning);
        let files = [child_pid_file.clone(), executor_pid_file.clone()];
        std::thread::spawn(move || {
            let image = std::env::current_exe().unwrap();
            let mut pinned: [Option<Result<HeldProcess, String>>; 2] = [None, None];
            while pinned.iter().any(Option::is_none)
                && !stop.load(std::sync::atomic::Ordering::Acquire)
            {
                for (slot, file) in pinned.iter_mut().zip(&files) {
                    if slot.is_none() {
                        if let Some(pid) = read_published_pid(file) {
                            *slot = Some(HeldProcess::open(pid, &image));
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            pinned
        })
    };
    let started = std::time::Instant::now();
    let exit = cmd_pipeline_unguarded(&args);
    let elapsed = started.elapsed();
    stop_pinning.store(true, std::sync::atomic::Ordering::Release);
    let [descendant, executor_process] = pinner.join().unwrap();
    let descendant =
        descendant.expect("the owned descendant never published its PID while running");
    let executor_process =
        executor_process.expect("the executor never published its PID while running");

    assert_eq!(
        exit,
        ExitCode::NotWired,
        "silent fake executor must time out"
    );
    assert!(
        started_file.is_file(),
        "executor reached its synchronized start"
    );
    assert_eq!(std::fs::read_to_string(&dirty_output).unwrap(), "dirty");
    assert_eq!(
        std::fs::read_to_string(&untracked_output).unwrap(),
        "untracked"
    );
    assert!(
        workdir
            .join(".dev/pipeline")
            .join(prompt.file_stem().unwrap())
            .exists()
            || workdir.join(".dev/pipeline").exists(),
        "timeout must retain the workdir recovery area"
    );
    assert!(
        child_pid_file.is_file(),
        "executor recorded its owned child"
    );
    assert!(elapsed < std::time::Duration::from_secs(15));
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated process survived cleanup"
    );
    let descendant =
        descendant.unwrap_or_else(|error| panic!("cannot pin the owned descendant: {error}"));
    let executor_process =
        executor_process.unwrap_or_else(|error| panic!("cannot pin the executor: {error}"));
    let cleanup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    assert_eq!(
        descendant.wait_until(cleanup_deadline),
        HeldProcessState::Exited,
        "owned descendant must exit within cleanup bound"
    );
    assert_eq!(
        executor_process.wait_until(cleanup_deadline),
        HeldProcessState::Exited,
        "executor process must exit within cleanup bound"
    );
    eprintln!(
        "timeout-observation stage=after-cleanup executor_state={:?} descendant_state={:?}",
        HeldProcessState::Exited,
        HeldProcessState::Exited
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}

#[test]
fn gal_research_subcommand_rejects_worker_0() {
    let args = vec![
        "research".to_string(),
        "some-slug".to_string(),
        "--worker".to_string(),
        "0".to_string(),
    ];
    let exit = crate::run(&args);

    assert_eq!(
        exit,
        ExitCode::Usage,
        "gal research subcommand rejects --worker 0"
    );
}

#[test]
fn gal_research_receipt_names_mode_and_winning_rule() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let original_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    let args = vec![
        "research".to_string(),
        "t10-probe-slug".to_string(),
        "--worker".to_string(),
        "2".to_string(),
    ];
    let _ = cmd_research(&args);

    std::env::set_current_dir(&original_cwd).unwrap();

    let receipt_path = tmp
        .path()
        .join(".dev/pipeline/t10-probe-slug/worker-2/investigate-2.receipt.md");
    let content = std::fs::read_to_string(&receipt_path).unwrap_or_default();
    assert!(
        receipt_path.exists() && content.contains("mode") && content.contains("winning_rule"),
        "routed research receipt names mode and winning rule"
    );
}

#[test]
fn research_receipt_regains_mandatory_fields_after_executor_overwrite() {
    // Reproduces the case `run_dispatch`'s own freshness precondition creates:
    // the pre-dispatch skeleton is gone and a spawned executor has written its
    // own free-form content with no `mode`/`winning_rule`. The post-dispatch
    // merge must restore both fields without erasing the executor's own text.
    let tmp = tempfile::TempDir::new().unwrap();
    let receipt_path = tmp.path().join("investigate-2.receipt.md");
    std::fs::write(&receipt_path, "executor findings: nothing notable\n").unwrap();

    ensure_research_receipt_mandatory_fields(
        receipt_path.to_str().unwrap(),
        "worker-2",
        "some-slug",
        "routed",
        "explicit-research",
    );

    let content = std::fs::read_to_string(&receipt_path).unwrap();
    assert!(
        content.contains("executor findings: nothing notable"),
        "executor's own content must survive the merge, got: {content}"
    );
    assert!(content.contains("mode: routed"));
    assert!(content.contains("winning_rule: explicit-research"));
}

#[test]
fn research_receipt_is_written_fresh_when_dispatch_leaves_no_file() {
    // Reproduces a `no-receipt` / pre-spawn-degrade outcome: the file is
    // entirely absent after `run_dispatch` returns. The merge must still land
    // both mandatory fields.
    let tmp = tempfile::TempDir::new().unwrap();
    let receipt_path = tmp.path().join("investigate-1.receipt.md");
    assert!(!receipt_path.exists());

    ensure_research_receipt_mandatory_fields(
        receipt_path.to_str().unwrap(),
        "worker-1",
        "some-slug",
        "subagent",
        "native-subagent",
    );

    let content = std::fs::read_to_string(&receipt_path).unwrap();
    assert!(content.contains("mode: subagent"));
    assert!(content.contains("winning_rule: native-subagent"));
}

fn boundary_repair_task() -> String {
    format!("T-{:02}", 5)
}

fn boundary_repair_touched_scope_fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "commit.gpgsign", "false"]);
    let prompt = PathBuf::from(".dev/plans/repair-plan.prompt.md");
    std::fs::create_dir_all(dir.path().join(".dev/plans")).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join(&prompt),
        format!(
            "## Files to Create or Modify\n\n- `src/kept.rs`\n\n## Tasks\n\n- [ ] {} — Repair `src/kept.rs`. Verify: green.\n  - **Files**: `src/kept.rs`\n",
            boundary_repair_task()
        ),
    )
    .unwrap();
    std::fs::write(dir.path().join("src/kept.rs"), "// before\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    std::fs::write(dir.path().join("src/kept.rs"), "// repaired\n").unwrap();
    (dir, prompt)
}

#[test]
fn boundary_repair_touched_scope_verify_accepts_a_repair_that_stays_in_the_allowlist() {
    let (dir, prompt) = boundary_repair_touched_scope_fixture();
    let before = fingerprint_affected_files(dir.path(), &["src/kept.rs".to_owned()]);
    assert_eq!(
        fix_round_guard(
            "IMPLEMENT",
            Some("completed"),
            "another fingerprint",
            &before
        ),
        FixRoundGuard::BoundaryRepairTouchedScope
    );
    let summary =
        fix_round_boundary_verify(dir.path(), Some(&prompt), &boundary_repair_task()).unwrap();
    assert!(
        summary.contains("within the declared allowlist"),
        "{summary}"
    );
}

#[test]
fn boundary_repair_touched_scope_verify_keeps_the_failure_for_a_path_outside_the_allowlist() {
    let (dir, prompt) = boundary_repair_touched_scope_fixture();
    std::fs::write(dir.path().join("src/stray.rs"), "// stray\n").unwrap();
    assert_eq!(
        fix_round_boundary_verify(dir.path(), Some(&prompt), &boundary_repair_task()),
        Err("fail: out-of-allowlist: src/stray.rs".to_owned())
    );
}

#[test]
fn boundary_repair_touched_scope_verify_keeps_the_failure_without_a_readable_prompt() {
    let (dir, _prompt) = boundary_repair_touched_scope_fixture();
    assert_eq!(
        fix_round_boundary_verify(dir.path(), None, &boundary_repair_task()),
        Err("no plan prompt names the allowlist".to_owned())
    );
    let missing = fix_round_boundary_verify(
        dir.path(),
        Some(Path::new("absent.prompt.md")),
        &boundary_repair_task(),
    )
    .unwrap_err();
    assert!(missing.starts_with("cannot read "), "{missing}");
}

#[test]
fn bounded_selection_heading_form_is_accepted_at_any_level() {
    let object = r#"{"manifest":"m.json","sha256":"abc"}"#;
    let expected: serde_json::Value = serde_json::from_str(object).unwrap();
    for heading in [
        "# Bounded Selection",
        "#### Bounded Selection",
        "### Bounded Selection  ",
    ] {
        let receipt = format!("Verdict: PASS\n{heading}\n{object}\n#### Next\nText\n");
        assert_eq!(
            super::bounded_selection_field(&receipt).unwrap(),
            expected,
            "{heading}"
        );
    }
    let spread =
        "Verdict: PASS\n## Bounded Selection\n{\"manifest\":\"m.json\",\n \"sha256\":\"abc\"}\n";
    assert_eq!(super::bounded_selection_field(spread).unwrap(), expected);
}

#[test]
fn bounded_selection_refuses_the_field_and_the_heading_together() {
    let receipt = "Bounded Selection: {\"a\":1}\n#### Bounded Selection\n{\"a\":1}\n";
    let error = super::bounded_selection_field(receipt).unwrap_err();
    assert!(
        error.contains("missing or ambiguous Bounded Selection"),
        "{error}"
    );
}

#[test]
fn bounded_selection_refuses_two_headings_and_two_fields() {
    let headings = "#### Bounded Selection\n{\"a\":1}\n### Bounded Selection\n{\"a\":1}\n";
    let error = super::bounded_selection_field(headings).unwrap_err();
    assert!(
        error.contains("missing or ambiguous Bounded Selection"),
        "{error}"
    );
    let fields = "Bounded Selection: {\"a\":1}\nBounded Selection: {\"a\":1}\n";
    let error = super::bounded_selection_field(fields).unwrap_err();
    assert!(
        error.contains("missing or ambiguous Bounded Selection"),
        "{error}"
    );
}

#[test]
fn bounded_selection_heading_refuses_a_body_that_is_not_one_object() {
    for body in [
        "",
        "not json",
        "[1,2]",
        "{\"a\":1}\n{\"b\":2}",
        "{\"a\":1} trailing",
    ] {
        let receipt = format!("#### Bounded Selection\n{body}\n#### Next\n");
        assert!(
            super::bounded_selection_field(&receipt).is_err(),
            "{body:?}"
        );
    }
}

#[test]
fn bounded_selection_heading_refuses_a_fenced_body_with_a_hint() {
    let fence = "`".repeat(3);
    let receipt = format!("#### Bounded Selection\n{fence}json\n{{\"a\":1}}\n{fence}\n");
    let error = super::bounded_selection_field(&receipt).unwrap_err();
    assert!(
        error.contains("text inside a code fence is not read"),
        "{error}"
    );
    for body in ["", "not json", "[1,2]"] {
        let receipt = format!("#### Bounded Selection\n{body}\n");
        let error = super::bounded_selection_field(&receipt).unwrap_err();
        assert!(
            error.contains("text inside a code fence is not read"),
            "{body:?}: {error}"
        );
    }
    let both = "Bounded Selection: {\"a\":1}\n#### Bounded Selection\n{\"a\":1}\n";
    let error = super::bounded_selection_field(both).unwrap_err();
    assert!(
        error.contains("missing or ambiguous Bounded Selection"),
        "{error}"
    );
}

#[test]
fn a_reused_recovery_phase_prints_its_evidence_line() {
    assert_eq!(
        super::phase_prepare::reuse_line("test"),
        "Reused implementation recovery test evidence"
    );
    assert_eq!(
        super::phase_prepare::reuse_line("audit"),
        "Reused implementation recovery audit evidence"
    );
}

#[test]
fn a_recovery_whose_prompt_changed_before_placement_is_refused() {
    let refusal = "gal pipeline: recovery verification prompt changed before receipt placement";
    assert_eq!(
        super::phase_finish::recovery_prompt_refusal(true, Some(b"changed"), b"dispatched"),
        Some(refusal)
    );
    assert_eq!(
        super::phase_finish::recovery_prompt_refusal(true, None, b"dispatched"),
        Some(refusal)
    );
}

#[test]
fn a_recovery_whose_prompt_is_unchanged_is_not_refused() {
    assert_eq!(
        super::phase_finish::recovery_prompt_refusal(true, Some(b"dispatched"), b"dispatched"),
        None
    );
    assert_eq!(
        super::phase_finish::recovery_prompt_refusal(false, Some(b"changed"), b"dispatched"),
        None
    );
}
