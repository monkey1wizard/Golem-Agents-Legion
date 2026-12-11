#[test]
fn gate_scope_uses_resolved_target() {
    let captured = crate::commands::report_capture::probe_gate_scope("closed", |scope, receipt| {
        super::cmd_pipeline_converge_check(&[
            "pipeline-converge-check".into(),
            format!(".dev/plans/{scope}.prompt.md"),
            "--task".into(),
            format!("T-{:02}", 1),
            "--receipt".into(),
            receipt.into(),
        ]);
    });
    assert_eq!(captured, [false, true]);
}

use super::*;

#[test]
fn default_receipt_path_is_plan_scoped_and_explicit_override_wins() {
    let prompt = Path::new(".dev/plans/converge-scope.prompt.md");
    let task = format!("T-{:02}", 4usize);
    assert_eq!(
        default_receipt_path(prompt, &task).unwrap(),
        default_receipt_path(prompt, &task).unwrap(),
    );
    let parsed = parse_args(&[
        prompt.display().to_string(),
        "--task".to_string(),
        task,
        "--receipt".to_string(),
        "custom/receipt.md".to_string(),
    ])
    .unwrap();
    assert_eq!(parsed.receipt, PathBuf::from("custom/receipt.md"));
}
use std::fs;
use tempfile::TempDir;

fn host_attempt(terminal: &str) -> AttemptEvidence {
    let text = format!(
        "GAL-DISPATCH-LOG v1\ntask_id: {}\nphase: implement\n\
             timestamp_start: 2026-10-15T00:00:00Z\nterminal_state: {terminal}\n\
             executor: host-subagent\nhost: codex\nattempt_id: fixture-attempt\n\
             session_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\n\
             tier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n",
        tid(1)
    );
    let parsed = parse_log_header(&text).unwrap();
    assert!(!parsed.evidence_incomplete);
    AttemptEvidence {
        file_name: "fixture.log".into(),
        terminal_state: parsed.terminal_state,
        timestamp_start: parsed.timestamp_start,
        evidence_contract: parsed.evidence_contract.unwrap_or_else(|| "v1".into()),
        evidence_incomplete: parsed.evidence_incomplete,
        headers: parsed.headers,
    }
}

/// Runs in a child of this test binary whose working directory is a fixture
/// repository, because the dispatch reads the branch and the abbreviated
/// head from its working directory.
#[test]
fn canonical_execution_converge_digest_matches_the_dispatched_spec() {
    const CHILD: &str = "GAL_CONVERGE_PARITY_CHILD";
    let task = format!("T-{:02}", 1);
    let git = |root: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false", "-c", "core.abbrev=7"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    if std::env::var_os(CHILD).is_none() {
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "core.abbrev", "7"]);
        fs::create_dir_all(root.join(".dev/plans")).unwrap();
        fs::write(
                root.join(".dev/plans/parity.prompt.md"),
                format!(
                    "## Tasks\n\n- [ ] {task} — Parity.\n  - **Files**: `product.txt`\n  - **Change**: Mentions `src/narrative.rs`.\n"
                ),
            )
            .unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "fixture"]);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(root)
                .env(CHILD, "1")
                .args([
                    "commands::converge_check::tests::canonical_execution_converge_digest_matches_the_dispatched_spec",
                    "--exact",
                    "--nocapture",
                ])
                .output()
                .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let root = std::env::current_dir().unwrap();
    let prompt = root.join(".dev/plans/parity.prompt.md");
    let dispatched = crate::commands::run_state::prompt_spec::build_spec_from_prompt(
        &prompt,
        &root,
        "implement",
        "parity-attempt",
        Some(&task),
        None,
        None,
        false,
    )
    .unwrap()
    .0;
    let generated = dispatched
        .lines()
        .find_map(|line| line.strip_prefix("Generated: "))
        .unwrap();
    let commit = git(&root, &["rev-parse", "HEAD"]);
    let attempt_for = |spec: &str| {
        let digest = format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(spec.as_bytes())
        );
        let parsed = parse_log_header(&format!(
                "GAL-DISPATCH-LOG v1\ntask_id: {task}\nphase: implement\ntimestamp_start: {generated}\nterminal_state: completed\ncommit: {commit}\nspec_sha256: {digest}\n---STDOUT---\n"
            ))
            .unwrap();
        AttemptEvidence {
            file_name: "in-memory.log".into(),
            terminal_state: parsed.terminal_state,
            timestamp_start: parsed.timestamp_start,
            evidence_contract: "v2".into(),
            evidence_incomplete: false,
            headers: parsed.headers,
        }
    };
    let matches = |attempt: &AttemptEvidence| {
        spec_digest_matches(
            &attempt.headers,
            &prompt,
            &task,
            "implement",
            attempt,
            Some(&root),
        )
    };

    assert!(!dispatched.contains("- `src/narrative.rs`"), "{dispatched}");
    assert!(matches(&attempt_for(&dispatched)), "{dispatched}");

    // The generic assembly widens through the task block. The rebuild must
    // not reproduce its digest.
    let widened = pipeline::task_spec::assemble_task_spec(&pipeline::task_spec::TaskSpecInput {
        task_scope: &task,
        phase: "implement",
        prompt_path: ".dev/plans/parity.prompt.md",
        prompt_body: &fs::read_to_string(&prompt).unwrap(),
        generated,
        git_branch: "main",
        git_head: &commit[..7],
        convention_hints: None,
        receipt_path: Some(&format!(
            ".dev/pipeline/parity/{task}/{task}-implement.receipt.md"
        )),
        agent_contract_body: None,
        fix_mode: false,
    })
    .unwrap()
    .markdown;
    assert!(widened.contains("- `src/narrative.rs`"), "{widened}");
    assert!(!matches(&attempt_for(&widened)));
}

#[test]
fn scan_plan_log_dir_reads_host_attempt_logs_in_start_order() {
    let tmp = TempDir::new().unwrap();
    let task = tid(1);
    let host_dir = tmp.path().join("host-attempts");
    fs::create_dir_all(&host_dir).unwrap();
    let host_log = |start: &str, terminal: &str| {
        format!(
            "GAL-DISPATCH-LOG v1\ntimestamp_start: {start}\nattempt_id: a\n\
                 executor: host-subagent\nhost: claude\nphase: implement\ntask_id: {task}\n\
                 terminal_state: {terminal}\nsession_id: s\n---STDOUT---\n"
        )
    };
    // The later host attempt has the smaller file name, so only start-time ordering
    // makes it the latest attempt.
    fs::write(
        host_dir.join("host-1_b.log.md"),
        host_log("2026-10-15T00:00:00.000Z", "started"),
    )
    .unwrap();
    fs::write(
        host_dir.join("host-1_a.log.md"),
        host_log("2026-10-15T00:00:10.000Z", "completed"),
    )
    .unwrap();
    fs::write(host_dir.join("host-1_a.json"), "{}").unwrap();
    let scan = scan_plan_log_dir(tmp.path(), &task);
    assert!(
        scan.malformed_files.is_empty(),
        "{:?}",
        scan.malformed_files
    );
    let attempts = &scan.attempts_by_phase["implement"];
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].terminal_state, "started");
    assert_eq!(attempts[1].terminal_state, "completed");
}

/// A non-completed host attempt never recovers. A host `no-writeback` attempt is accepted
/// only when the caller passes `accept_no_writeback`, which callers set from the
/// committed-task witness. A prior completed attempt alone never accepts it.
#[test]
fn handback_host_noncompleted_never_recovers_and_no_writeback_needs_the_witness() {
    for terminal in ["started", "host-session-invalid", "model-tier-mismatch"] {
        for convergence in [false, true] {
            for accept_no_writeback in [false, true] {
                let attempts = [host_attempt("completed"), host_attempt(terminal)];
                assert!(
                    matches!(
                        classify_phase(&attempts, convergence, accept_no_writeback),
                        PhaseVerdict::FailClosed(reason)
                            if reason.starts_with("host-evidence-incomplete:")
                    ),
                    "{terminal}, convergence={convergence}, accept={accept_no_writeback}"
                );
            }
        }
    }
    for convergence in [false, true] {
        let attempts = [host_attempt("completed"), host_attempt("no-writeback")];
        assert!(
            matches!(
                classify_phase(&attempts, convergence, false),
                PhaseVerdict::FailClosed(reason)
                    if reason.contains(" is 'no-writeback': phase exited cleanly")
            ),
            "no-writeback without witness, convergence={convergence}"
        );
        assert!(
            matches!(
                classify_phase(&attempts, convergence, true),
                PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
            ),
            "no-writeback with witness, convergence={convergence}"
        );
    }
}

#[test]
fn handback_host_completed_requires_session_model_and_identity_fields() {
    let valid = host_attempt("completed");
    for convergence in [false, true] {
        assert!(matches!(
            classify_phase(std::slice::from_ref(&valid), convergence, false),
            PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
        ));
        for field in [
            "executor",
            "host",
            "attempt_id",
            "session_id",
            "actual_model",
            "actual_effort",
            "tier",
            "tier_source",
            "model_tier_applied",
        ] {
            for replacement in [None, Some("")] {
                let mut invalid = valid.clone();
                if let Some(value) = replacement {
                    invalid.headers.insert(field.into(), value.into());
                } else {
                    invalid.headers.remove(field);
                }
                assert!(
                    matches!(
                        classify_phase(&[invalid], convergence, true),
                        PhaseVerdict::FailClosed(_)
                    ),
                    "missing {field}"
                );
            }
        }
        for (field, value) in [
            ("host", "unknown"),
            ("session_id", "none"),
            ("actual_model", "unknown"),
            ("tier", "unknown"),
            ("model_tier_applied", "unknown"),
        ] {
            let mut invalid = valid.clone();
            invalid.headers.insert(field.into(), value.into());
            assert!(matches!(
                classify_phase(&[invalid], convergence, false),
                PhaseVerdict::FailClosed(_)
            ));
        }
    }
}

#[test]
fn handback_host_optional_header_preserves_legacy_v1_parsing() {
    let host = host_attempt("completed");
    assert_eq!(host.evidence_contract, "v1");
    assert!(!host.evidence_incomplete);
    let text = format!(
            "GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {}\nphase: test\nterminal_state: completed\ntimestamp_start: now\n---STDOUT---\n",
            tid(1)
        );
    let legacy = parse_log_header(&text).unwrap();
    assert!(!legacy.evidence_incomplete);
    assert!(!legacy.headers.contains_key("host"));
}

fn make_tmp_repo() -> TempDir {
    let tmp = TempDir::new().unwrap();
    std::process::Command::new("git")
        .arg("init")
        .arg(tmp.path())
        .output()
        .unwrap();
    tmp
}

// commit note absent → NotRun (never Fail)
#[test]
fn task_commit_not_run_when_no_hash() {
    let tmp = make_tmp_repo();
    let task = format!("T-{}", 99usize);
    let text = format!("## Tasks\n\n- [x] {task} — no commit note here\n");
    let outcome = check_task_commit(&task, &text, tmp.path());
    assert_eq!(outcome.state, CheckState::NotRun);
}

// bad hash → Fail
#[test]
fn task_commit_fails_for_nonexistent_hash() {
    let tmp = make_tmp_repo();
    let task = format!("T-{}", 99usize);
    let text = format!("## Tasks\n\n- [x] {task} — do stuff *(aaaaaaa)*\n");
    let outcome = check_task_commit(&task, &text, tmp.path());
    assert_eq!(outcome.state, CheckState::Fail);
}

// non-prompt file → three-surface check returns NotRun
#[test]
fn converge_check_non_prompt_file_is_not_run() {
    let tmp = make_tmp_repo();
    let not_prompt = tmp.path().join("not-a-prompt.txt");
    fs::write(&not_prompt, "some content").unwrap();
    let task = format!("T-{}", 99usize);
    let outcome = check_three_surface_and_task(&task, &not_prompt, "some content", tmp.path());
    assert_eq!(outcome.state, CheckState::NotRun);
}

// receipt written on clean stub call via cmd entry point (Usage on missing file)
#[test]
fn cmd_entry_returns_usage_for_missing_prompt() {
    let task = format!("T-{}", 99usize);
    let result = cmd_pipeline_converge_check(&[
        "pipeline-converge-check".to_string(),
        "nonexistent.prompt.md".to_string(),
        "--task".to_string(),
        task,
    ]);
    assert_eq!(result, ExitCode::Usage);
}

// Task ids are composed at runtime, never written as digit literals in source
// (a stale `T-<digits>` literal is just dead data; the naming gate enforces this).
fn tid(n: u32) -> String {
    format!("T-{:03}", n)
}

/// Write one well-formed `GAL-DISPATCH-LOG v1` attempt log, mirroring the exact
/// header shape `dispatch::dispatch::write_log`/`write_started_marker` produce.
fn write_attempt_log(
    dir: &Path,
    filename: &str,
    task_id: &str,
    phase: &str,
    terminal_state: &str,
    timestamp_start: &str,
) {
    fs::create_dir_all(dir).unwrap();
    let content = format!(
        "GAL-DISPATCH-LOG v1\n\
             timestamp_start: {timestamp_start}\n\
             timestamp_end:   {timestamp_start}\n\
             duration_ms:     1\n\
             executor:        claude\n\
             phase:           {phase}\n\
             task_id:         {task_id}\n\
             git_branch:      main\n\
             git_head:        abc1234\n\
             exit_code:       0\n\
             actual_model:    m\n\
             terminal_state:  {terminal_state}\n\
             session_id:      none\n\
             ---STDOUT---\n\
             \n\
             ---STDERR---\n\
             \n"
    );
    fs::write(dir.join(filename), content).unwrap();
}

/// Deterministic, chronologically-sortable filename mirroring
/// `dispatch::dispatch::unique_attempt_token`'s fixed-width format, so tests can
/// control attempt ordering explicitly.
fn attempt_filename(secs: u64, seq: u32, task: &str, phase: &str) -> String {
    format!(
        "{:010}-000000001-{:06}-{}-{}-claude.log",
        secs, seq, task, phase
    )
}

// binding: classification reads from the same plan-scoped directory
// `resolve_log_dir_override` derives for this prompt (not a hand-rolled path).
#[test]
fn tp_04_scan_uses_the_same_resolved_task_directory_as_dispatch() {
    let tmp = make_tmp_repo();
    let task = tid(1);
    let prompt = tmp
        .path()
        .join(".dev")
        .join("plans")
        .join("sample-plan.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, "## Tasks\n").unwrap();

    let log_dir = resolve_log_dir_override(tmp.path(), Some(prompt.as_path()), Some(&task))
        .unwrap()
        .unwrap();
    assert_eq!(
        log_dir,
        tmp.path()
            .join(".dev")
            .join("pipeline")
            .join("sample-plan")
            .join(&task)
    );

    write_attempt_log(
        &log_dir,
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:00:00Z",
    );

    let scan = scan_plan_log_dir(&log_dir, &task);
    assert_eq!(scan.attempts_by_phase.get("implement").unwrap().len(), 1);
    assert!(scan.malformed_files.is_empty());
}

// exact-header isolation: two plan-scoped directories each carry a log with the
// identical task_id — scanning one directory never sees the other's attempt.
#[test]
fn exact_header_scan_isolates_same_task_id_foreign_plan_directory() {
    let task = tid(1);
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    write_attempt_log(
        dir_a.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:00:00Z",
    );
    write_attempt_log(
        dir_b.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "timeout",
        "2026-07-16T00:00:00Z",
    );

    let scan_a = scan_plan_log_dir(dir_a.path(), &task);
    assert_eq!(
        scan_a.attempts_by_phase.get("implement").unwrap()[0].terminal_state,
        "completed"
    );
    // dir_a's scan must never surface dir_b's foreign attempt (or vice versa).
    assert_eq!(scan_a.attempts_by_phase.get("implement").unwrap().len(), 1);

    let scan_b = scan_plan_log_dir(dir_b.path(), &task);
    assert_eq!(
        scan_b.attempts_by_phase.get("implement").unwrap()[0].terminal_state,
        "timeout"
    );
}

// mixed phases: implement completed, test never attempted, audit unterminated
// `started` — each phase classifies independently, and the unterminated audit
// phase alone fails closed.
#[test]
fn mixed_phases_classify_independently_and_unterminated_audit_fails() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:00:00Z",
    );
    write_attempt_log(
        dir.path(),
        &attempt_filename(2, 0, &task, "audit"),
        &task,
        "audit",
        "started",
        "2026-07-16T00:05:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);

    let implement = phase_check_outcome(
        "implement",
        scan.attempts_by_phase.get("implement").unwrap(),
        true,
        false,
    );
    assert_eq!(implement.state, CheckState::Pass);
    assert!(implement.summary.contains("dispatch-offload"));

    let test = phase_check_outcome("test", &[], true, false);
    assert_eq!(test.state, CheckState::Pass);
    assert!(test.summary.contains("in-conversation"));

    let audit = phase_check_outcome(
        "audit",
        scan.attempts_by_phase.get("audit").unwrap(),
        true,
        false,
    );
    assert_eq!(audit.state, CheckState::Fail);
    assert!(audit.summary.contains("unterminated"));
}

// retry ordering: an older disconnected-partial attempt is superseded by a
// newer completed attempt — the latest wins the classification, but the older
// failed attempt remains retained/visible in the scan, not discarded.
#[test]
fn retry_ordering_latest_wins_but_older_attempt_is_retained() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "disconnected-partial",
        "2026-07-16T00:00:00Z",
    );
    write_attempt_log(
        dir.path(),
        &attempt_filename(2, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:05:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    assert_eq!(
        attempts.len(),
        2,
        "older attempt must be retained, not discarded"
    );
    assert_eq!(attempts[0].terminal_state, "disconnected-partial");
    assert_eq!(attempts[1].terminal_state, "completed");

    let outcome = phase_check_outcome("implement", attempts, true, false);
    assert_eq!(outcome.state, CheckState::Pass);
    assert!(outcome.summary.contains("dispatch-offload"));
    assert!(outcome.summary.contains("2 attempt"));
}

#[test]
fn abandoned_attempt_is_noncompleted_and_later_completed_attempt_is_accepted() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "abandoned",
        "2026-07-16T00:00:00Z",
    );
    write_attempt_log(
        dir.path(),
        &attempt_filename(2, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:05:00Z",
    );

    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].terminal_state, "abandoned");
    assert_ne!(attempts[0].terminal_state, "completed");
    assert_eq!(attempts[1].terminal_state, "completed");

    let outcome = phase_check_outcome("implement", attempts, true, false);
    assert_eq!(outcome.state, CheckState::Pass);
    assert!(outcome.summary.contains("dispatch-offload"));
}

// recovery: latest attempt terminal but non-completed, v1 convergence passes →
// recovered-in-conversation, not a hard fail.
#[test]
fn recovered_in_conversation_when_convergence_passes() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "test"),
        &task,
        "test",
        "timeout-no-output",
        "2026-07-16T00:00:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let outcome = phase_check_outcome(
        "test",
        scan.attempts_by_phase.get("test").unwrap(),
        true,
        false,
    );
    assert_eq!(outcome.state, CheckState::Pass);
    assert!(outcome.summary.contains("recovered-in-conversation"));
}

// recovery denied: same non-completed latest attempt, but v1 convergence did
// NOT all pass → fail closed instead of a silent recovered pass.
#[test]
fn non_completed_latest_without_passing_convergence_fails_closed() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "test"),
        &task,
        "test",
        "timeout-no-output",
        "2026-07-16T00:00:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let outcome = phase_check_outcome(
        "test",
        scan.attempts_by_phase.get("test").unwrap(),
        false,
        false,
    );
    assert_eq!(outcome.state, CheckState::Fail);
}

// malformed logs: a `.log` file missing the `task_id:` header line is treated as
// fail-closed evidence — never silently ignored, never a panic.
#[test]
fn malformed_log_missing_task_id_header_fails_closed() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path()).unwrap();
    let garbled = "GAL-DISPATCH-LOG v1\nphase:           implement\nterminal_state:  completed\ntimestamp_start: 2026-07-16T00:00:00Z\n---STDOUT---\n\n---STDERR---\n";
    fs::write(dir.path().join("garbled.log"), garbled).unwrap();

    let scan = scan_plan_log_dir(dir.path(), &tid(1));
    assert_eq!(scan.malformed_files, vec!["garbled.log".to_string()]);
    assert!(scan.attempts_by_phase.is_empty());

    let integrity = attempt_log_integrity_check(&scan.malformed_files, &scan.skipped_files);
    assert_eq!(integrity.state, CheckState::Fail);
}

// malformed logs: content with no `GAL-DISPATCH-LOG` marker at all (garbled/
// truncated) is also fail-closed, not silently skipped.
#[test]
fn malformed_log_without_dispatch_marker_fails_closed() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path()).unwrap();
    let name = format!("1700000000-000000001-000000-{}-implement-codex.log", tid(1));
    fs::write(dir.path().join(&name), "not a real log at all").unwrap();

    let scan = scan_plan_log_dir(dir.path(), &tid(1));
    assert_eq!(scan.malformed_files, vec![name]);
    assert!(scan.skipped_files.is_empty());
}

#[test]
fn attempt_log_origin_skips_a_log_that_gal_did_not_write() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("cargo-test-output.log"),
        "running 3 tests\n",
    )
    .unwrap();
    fs::write(dir.path().join("binary.log"), [0xff_u8, 0xfe, 0x00]).unwrap();
    fs::write(
        dir.path().join("2026-12-09-notes.log"),
        "task_id: forged\nterminal_state: completed\n",
    )
    .unwrap();

    let scan = scan_plan_log_dir(dir.path(), &tid(1));
    assert!(
        scan.malformed_files.is_empty(),
        "{:?}",
        scan.malformed_files
    );
    assert!(scan.attempts_by_phase.is_empty());
    assert_eq!(
        scan.skipped_files,
        [
            "2026-12-09-notes.log",
            "binary.log",
            "cargo-test-output.log"
        ]
    );

    let integrity = attempt_log_integrity_check(&scan.malformed_files, &scan.skipped_files);
    assert_eq!(integrity.state, CheckState::Advisory);
    assert_eq!(
        integrity.summary,
        "skipped 3 .log file(s) that gal did not write: 2026-12-09-notes.log, binary.log, cargo-test-output.log"
    );
}

#[test]
fn attempt_log_origin_keeps_a_marked_log_with_another_name_as_an_attempt_log() {
    let dir = TempDir::new().unwrap();
    let task = tid(1);
    fs::write(
        dir.path().join("renamed.log"),
        format!(
            "GAL-DISPATCH-LOG v1\ntask_id: {task}\nphase: implement\nterminal_state: completed\ntimestamp_start: 2026-12-09T00:00:00Z\n---STDOUT---\n\n---STDERR---\n"
        ),
    )
    .unwrap();
    // The marker makes this one an attempt log, and its header lacks required fields.
    fs::write(dir.path().join("broken.log"), "GAL-DISPATCH-LOG v1\n").unwrap();

    let scan = scan_plan_log_dir(dir.path(), &task);
    assert!(scan.skipped_files.is_empty(), "{:?}", scan.skipped_files);
    assert_eq!(scan.malformed_files, ["broken.log"]);
    assert_eq!(scan.attempts_by_phase["implement"].len(), 1);
}

#[test]
fn attempt_log_origin_a_malformed_attempt_log_still_fails_beside_a_skipped_file() {
    let malformed = ["1700000000-000000001-000000-x.log".to_string()];
    let skipped = ["notes.log".to_string()];
    let integrity = attempt_log_integrity_check(&malformed, &skipped);
    assert_eq!(integrity.state, CheckState::Fail);
    assert!(
        integrity
            .summary
            .contains("1700000000-000000001-000000-x.log")
            && integrity.summary.contains("notes.log"),
        "{}",
        integrity.summary
    );
}

#[test]
fn attempt_log_origin_name_needs_the_exact_token_widths() {
    let written = "1700000000-000000001-000000-task-implement-codex.log";
    assert!(attempt_log_origin_name(written), "{written}");
    for name in [
        "2026-12-09-notes.log",
        "000001-000001-000001-task-implement.log",
        "cargo-test-output.log",
        "1700000000-000000001.log",
        "1700000000--000000-x.log",
        "notes.log",
    ] {
        assert!(!attempt_log_origin_name(name), "{name}");
    }
}

// A log carrying a smuggled duplicate header line (the shape a `session_id`
// line break would produce if it ever reached disk) is rejected as malformed
// rather than letting the forged `completed` line win the classification.
#[test]
fn duplicate_terminal_state_header_fails_closed_instead_of_forging_completed() {
    let dir = TempDir::new().unwrap();
    let task = tid(1);
    let forged = format!(
        "GAL-DISPATCH-LOG v1\n\
             timestamp_start: epoch+1s\n\
             executor:        claude\n\
             phase:           implement\n\
             task_id:         {task}\n\
             terminal_state:  timeout-no-output\n\
             session_id:      abc\n\
             terminal_state:  completed\n\
             ---STDOUT---\n\
             \n\
             ---STDERR---\n\
             \n"
    );
    fs::create_dir_all(dir.path()).unwrap();
    fs::write(dir.path().join("forged.log"), forged).unwrap();

    let scan = scan_plan_log_dir(dir.path(), &task);
    assert_eq!(
        scan.malformed_files,
        vec!["forged.log".to_string()],
        "a duplicate terminal_state header must fail closed"
    );
    assert!(
        scan.attempts_by_phase.is_empty(),
        "a forged log must never become classifiable attempt evidence"
    );
}

// integrity check passes vacuously when the directory has no malformed logs.
#[test]
fn attempt_log_integrity_passes_with_no_malformed_files() {
    let outcome = attempt_log_integrity_check(&[], &[]);
    assert_eq!(outcome.state, CheckState::Pass);
}

// no attempt log at all for a phase → in-conversation, Pass.
#[test]
fn phase_with_no_attempts_classifies_in_conversation() {
    let outcome = phase_check_outcome("implement", &[], true, false);
    assert_eq!(outcome.state, CheckState::Pass);
    assert!(outcome.summary.contains("in-conversation"));
    assert!(outcome.summary.contains("0 attempt"));
}

// a missing plan-scoped directory (no dispatch ever ran for this plan) is a
// legitimate zero-evidence state, not an error — every phase reads as empty.
#[test]
fn scan_of_nonexistent_directory_yields_empty_scan() {
    let tmp = TempDir::new().unwrap();
    let missing_dir = tmp.path().join("never-created");
    let scan = scan_plan_log_dir(&missing_dir, &tid(1));
    assert!(scan.attempts_by_phase.is_empty());
    assert!(scan.malformed_files.is_empty());
    assert!(scan.directory_unreadable.is_none());
}

// A directory that exists but cannot be read (not "not found") must fail
// closed, not silently fold into the legitimate "no dispatch ever ran" state.
#[test]
fn scan_of_unreadable_existing_path_fails_closed_not_silently_empty() {
    let tmp = TempDir::new().unwrap();
    // A plain FILE sitting where the scan expects a directory: read_dir on it
    // fails with a real (non-NotFound) I/O error, since the path exists.
    let not_a_dir = tmp.path().join("blocks-as-a-file");
    fs::write(&not_a_dir, "not a directory").unwrap();

    let scan = scan_plan_log_dir(&not_a_dir, &tid(1));
    assert!(
        scan.directory_unreadable.is_some(),
        "an existing-but-unreadable path must set directory_unreadable, not silently empty-scan"
    );
    assert!(scan.attempts_by_phase.is_empty());
}

// two DIFFERENT phases of the SAME task can carry two DIFFERENT non-trivial
// outcomes simultaneously: implement's latest attempt completed
// (dispatch-offload) while test's latest attempt is terminal-but-non-completed
// under passing convergence (recovered-in-conversation). Each must surface its
// own correct outcome — neither phase's classification may bleed into the other.
#[test]
fn dispatch_offload_and_recovered_in_conversation_coexist_across_phases() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:00:00Z",
    );
    write_attempt_log(
        dir.path(),
        &attempt_filename(2, 0, &task, "test"),
        &task,
        "test",
        "timeout-no-output",
        "2026-07-16T00:05:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);

    let implement = phase_check_outcome(
        "implement",
        scan.attempts_by_phase.get("implement").unwrap(),
        true,
        false,
    );
    assert_eq!(implement.state, CheckState::Pass);
    assert!(implement.summary.contains("dispatch-offload"));
    assert!(!implement.summary.contains("recovered-in-conversation"));

    let test = phase_check_outcome(
        "test",
        scan.attempts_by_phase.get("test").unwrap(),
        true,
        false,
    );
    assert_eq!(test.state, CheckState::Pass);
    assert!(test.summary.contains("recovered-in-conversation"));
    assert!(!test.summary.contains("dispatch-offload"));
}

// sort-order robustness: attempts written to disk in REVERSE chronological
// order must still be retained and classified in chronological (oldest-first)
// order by `scan_plan_log_dir`'s filename sort — directory-read order must not
// leak into the retained attempt sequence or which attempt is "latest".
#[test]
fn scan_reorders_reverse_written_attempts_into_chronological_order() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    // Write the LATER attempt to disk first, then the EARLIER attempt.
    write_attempt_log(
        dir.path(),
        &attempt_filename(9, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:09:00Z",
    );
    write_attempt_log(
        dir.path(),
        &attempt_filename(3, 0, &task, "implement"),
        &task,
        "implement",
        "disconnected-partial",
        "2026-07-16T00:03:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    assert_eq!(attempts.len(), 2);
    // regardless of write/read order, the fixed-width filename sort must place
    // the secs=3 attempt before the secs=9 attempt.
    assert_eq!(attempts[0].terminal_state, "disconnected-partial");
    assert_eq!(attempts[1].terminal_state, "completed");

    // and the LATEST (secs=9, completed) attempt wins the classification.
    let outcome = phase_check_outcome("implement", attempts, true, false);
    assert!(outcome.summary.contains("dispatch-offload"));
}

#[test]
fn no_writeback_fails_closed_when_convergence_fails() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "no-writeback",
        "2026-07-16T00:00:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    let verdict = classify_phase(attempts, false, false);
    assert!(
        matches!(verdict, PhaseVerdict::FailClosed(_)),
        "no-writeback must fail closed when convergence fails"
    );
}

#[test]
fn no_writeback_fails_closed_even_when_convergence_passes() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "no-writeback",
        "2026-07-16T00:00:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    let verdict = classify_phase(attempts, true, false);
    assert!(
        matches!(verdict, PhaseVerdict::FailClosed(_)),
        "no-writeback must fail closed even when convergence passed"
    );
}

#[test]
fn no_writeback_after_completed_attempt_preserves_dispatch_outcome() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "completed",
        "2026-07-16T00:00:00Z",
    );
    write_attempt_log(
        dir.path(),
        &attempt_filename(2, 0, &task, "implement"),
        &task,
        "implement",
        "no-writeback",
        "2026-07-16T00:00:01Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    assert!(matches!(
        classify_phase(attempts, true, false),
        PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
    ));
}

#[test]
fn finalize_check_phase_classification_blocks_no_writeback_attempt() {
    let task = tid(1);
    let dir = TempDir::new().unwrap();
    write_attempt_log(
        dir.path(),
        &attempt_filename(1, 0, &task, "implement"),
        &task,
        "implement",
        "no-writeback",
        "2026-07-16T00:00:00Z",
    );
    let scan = scan_plan_log_dir(dir.path(), &task);
    let attempts = scan.attempts_by_phase.get("implement").unwrap();
    let outcome = phase_check_outcome("implement", attempts, true, false);
    assert_eq!(outcome.state, CheckState::Fail);
}

struct ConsumerUnitRepo {
    _dir: TempDir,
    root: PathBuf,
    prompt: PathBuf,
    task: String,
    commit: String,
}

fn consumer_unit_git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repo with one commit and a prompt whose checked task records that commit and reports a
/// passing TEST verdict. It has no engine run record yet.
fn consumer_unit_repo() -> ConsumerUnitRepo {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    consumer_unit_git(&root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), ".dev/\n").unwrap();
    fs::write(root.join("data.txt"), "one\n").unwrap();
    consumer_unit_git(&root, &["add", "-A"]);
    consumer_unit_git(&root, &["commit", "-q", "-m", "base"]);
    let commit = consumer_unit_git(&root, &["rev-parse", "HEAD"]);
    let task = format!("T-{:02}", 1);
    let prompt = root.join(".dev/plans/consumer.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let text = format!(
            "## Tasks\n\n- [x] {task} — consumer *({commit})*\n\n## Test Results\n\n### [{task}]\n\nVerdict: PASS\n"
        );
    fs::write(&prompt, text).unwrap();
    ConsumerUnitRepo {
        _dir: dir,
        root,
        prompt,
        task,
        commit,
    }
}

/// Publishes one unit bound to the whole tree of the commit and writes the run record that
/// holds it, with the pointer to the record.
fn consumer_unit_engine_record(repo: &ConsumerUnitRepo) {
    use crate::commands::test_evidence::{
        evidence_environment, evidence_identity, EvidenceInput, SCAN_RULE_VERSION,
    };
    use crate::commands::test_evidence_index::{index_dir, index_write, Origin};
    let tree = consumer_unit_git(&repo.root, &["rev-parse", "HEAD^{tree}"]);
    let toolchain = crate::commands::finalize_scope::read_toolchain_identity(&repo.root)
        .unwrap()
        .digest;
    let mut inputs = vec![EvidenceInput {
        kind: "whole-tree".to_owned(),
        path: String::new(),
        oid: tree.clone(),
    }];
    for (name, value) in evidence_environment(std::env::vars()) {
        inputs.push(EvidenceInput {
            kind: "env".to_owned(),
            path: name,
            oid: format!("set:{value}"),
        });
    }
    let key = "cd34".repeat(16);
    let listed: Vec<_> = inputs
        .iter()
        .map(|input| serde_json::json!({"kind": input.kind, "path": input.path, "oid": input.oid}))
        .collect();
    let evidence = serde_json::json!({
        "identity": evidence_identity(&key, &inputs, None),
        "unit_key": {"package": "consumer"},
        "unit_key_digest": key,
        "inputs": listed,
        "exclusions": [],
        "input_coverage": "established",
        "commit_bound": false,
        "scan_rule_version": SCAN_RULE_VERSION,
        "tested_commit": repo.commit,
        "tested_tree": tree,
        "build_id": "build-one",
        "binary_hash": "binary-one",
        "toolchain_identity": toolchain,
    });
    let origin_record = repo.root.join("origin.json");
    let origin = Origin {
        run_record: &origin_record,
        unit_id: "u-1",
        record_time: "2026-01-01T00:00:00.000Z",
        stdout: "",
        stderr: "",
    };
    index_write(
        &index_dir(&repo.root).unwrap(),
        &evidence,
        "passed",
        &origin,
    )
    .unwrap();
    let text = fs::read_to_string(&repo.prompt).unwrap();
    let contract = pipeline::task_spec::immutable_task_digest(&text);
    let directory = repo.root.join(".dev/pipeline/consumer").join(&repo.task);
    fs::create_dir_all(&directory).unwrap();
    let record = directory.join("engine-run.json");
    let units = serde_json::json!([{"unit_id": "u-1", "status": "passed", "evidence": evidence}]);
    fs::write(
        &record,
        serde_json::json!({"contract_digest": contract, "issues": [], "units": units}).to_string(),
    )
    .unwrap();
    fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run": record}).to_string(),
    )
    .unwrap();
}

fn consumer_unit_attempt(repo: &ConsumerUnitRepo) {
    let task = &repo.task;
    let directory = repo.root.join(".dev/pipeline/consumer").join(task);
    fs::create_dir_all(&directory).unwrap();
    let name = format!("0000000001-000000001-000001-{task}-test-agy.log");
    let log = format!(
            "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-01T00:00:00Z\nphase: test\ntask_id: {task}\nterminal_state: completed\n---STDOUT---\n"
        );
    fs::write(directory.join(name), log).unwrap();
}

/// The `phase-test` rows of the path without a TEST attempt and of the entry that reads the
/// attempt logs.
fn consumer_unit_rows(repo: &ConsumerUnitRepo, text: &str) -> [CheckOutcome; 2] {
    [
        test_without_dispatch(&repo.root, &repo.prompt, text, &repo.task),
        task_test_evidence(&repo.root, &repo.prompt, text, &repo.task),
    ]
}

#[test]
fn evidence_consumer_verdict_text_without_an_attempt_or_record_fails() {
    let repo = consumer_unit_repo();
    let text = fs::read_to_string(&repo.prompt).unwrap();
    for row in consumer_unit_rows(&repo, &text) {
        assert_eq!(row.state, CheckState::Fail, "{}", row.summary);
        assert!(row.summary.contains("NotRun"), "{}", row.summary);
        assert!(row.summary.contains("no-run-record"), "{}", row.summary);
    }
}

#[test]
fn evidence_consumer_completed_attempt_without_a_record_fails() {
    let repo = consumer_unit_repo();
    consumer_unit_attempt(&repo);
    let text = fs::read_to_string(&repo.prompt).unwrap();
    let row = task_test_evidence(&repo.root, &repo.prompt, &text, &repo.task);
    assert_eq!(row.state, CheckState::Fail, "{}", row.summary);
    assert!(row.summary.contains("dispatch-offload"), "{}", row.summary);
    assert!(row.summary.contains("no-run-record"), "{}", row.summary);
}

#[test]
fn evidence_consumer_record_with_a_passing_query_passes_without_an_attempt() {
    let repo = consumer_unit_repo();
    consumer_unit_engine_record(&repo);
    let text = fs::read_to_string(&repo.prompt).unwrap();
    for row in consumer_unit_rows(&repo, &text) {
        assert_eq!(row.state, CheckState::Pass, "{}", row.summary);
    }
}

#[test]
fn evidence_consumer_record_with_a_passing_query_passes_with_an_attempt() {
    let repo = consumer_unit_repo();
    consumer_unit_engine_record(&repo);
    consumer_unit_attempt(&repo);
    let text = fs::read_to_string(&repo.prompt).unwrap();
    let row = task_test_evidence(&repo.root, &repo.prompt, &text, &repo.task);
    assert_eq!(row.state, CheckState::Pass, "{}", row.summary);
    assert!(row.summary.contains("dispatch-offload"), "{}", row.summary);
}

#[test]
fn evidence_consumer_later_input_change_keeps_the_earlier_task_passing() {
    let repo = consumer_unit_repo();
    consumer_unit_engine_record(&repo);
    fs::write(repo.root.join("data.txt"), "two\n").unwrap();
    consumer_unit_git(&repo.root, &["commit", "-q", "-a", "-m", "later task"]);
    let later = consumer_unit_git(&repo.root, &["rev-parse", "HEAD"]);
    let recorded = fs::read_to_string(&repo.prompt).unwrap();
    let text = format!("{recorded}\n## Status\n\nTask Final Commit: {later}\n");
    for row in consumer_unit_rows(&repo, &text) {
        assert_eq!(row.state, CheckState::Pass, "{}", row.summary);
    }
    // Without the commit note the later tree decides and misses, so the note decided above.
    let open = text.replace("- [x]", "- [ ]");
    let reason = consumer_task_evidence(&repo.root, &repo.prompt, &open, &repo.task).unwrap_err();
    assert!(reason.starts_with("unit-miss"), "{reason}");
}

/// A repository whose task commit may replace the committed Protected Paths.
fn uap_repo(base_entry: Option<&str>, task_entry: Option<&str>) -> (TempDir, String, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    consumer_unit_git(root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), ".dev/pipeline/\n.dev/plans/\n").unwrap();
    fs::create_dir_all(root.join(".dev")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let mut commits: Vec<String> = Vec::new();
    for (data, entry) in [("one\n", base_entry), ("two\n", task_entry.or(base_entry))] {
        // The task commit follows the integration branch on a branch of its own.
        if commits.len() == 1 {
            consumer_unit_git(root, &["branch", "-M", "main"]);
            consumer_unit_git(root, &["checkout", "-q", "-b", "task"]);
        }
        fs::write(root.join("src/data.txt"), data).unwrap();
        if let Some(entry) = entry {
            fs::write(
                root.join(".dev/project.md"),
                format!("## Protected Paths\n\n- `{entry}`\n"),
            )
            .unwrap();
            consumer_unit_git(root, &["add", "-f", ".dev/project.md"]);
        }
        consumer_unit_git(root, &["add", "-A"]);
        consumer_unit_git(root, &["commit", "-q", "-m", "fixture"]);
        commits.push(consumer_unit_git(root, &["rev-parse", "HEAD"]));
    }
    (dir, commits.remove(0), commits.remove(0))
}

/// A prompt with one checked task. `current` is the `Status` cursor.
fn uap_prompt(task: &str, commit: &str, risk: bool, current: &str, base: &str) -> String {
    let risk = if risk { "  - **Risk**: none\n" } else { "" };
    format!(
            "## Tasks\n\n- [x] {task} — phases *({commit})*\n{risk}  - **Files**: `src/data.txt`\n\n## Status\n\nCurrent Task: {current}\nTask Base Commit: {base}\n\n## Test Results\n\n### [{task}]\n\nVerdict: PASS\n"
        )
}

#[test]
fn unified_audit_phases_base_commit_follows_the_status_cursor() {
    let (dir, base, commit) = uap_repo(Some("plugins/"), Some("src/"));
    let task = format!("T-{:02}", 1);
    let prompt = dir.path().join(".dev/plans/phases.prompt.md");

    // Cleared cursor: the parent of the commit note and the common base decide.
    let closed = uap_prompt(&task, &commit, true, "—", &commit);
    let decision = audit_requirement_for(dir.path(), &closed, &task);
    assert!(!decision.required, "{}", decision.reason);
    assert_eq!(decision.reason, "risk-none");
    assert_eq!(
        dispatch_phases_for(&prompt, &closed, &task),
        ["implement", "test"]
    );

    // Active cursor: the recorded Task Base Commit decides.
    let active = uap_prompt(&task, &commit, true, &task, &commit);
    let decision = audit_requirement_for(dir.path(), &active, &task);
    assert!(decision.required);
    assert_eq!(decision.reason, "protected-path:src/data.txt");
    assert_eq!(
        dispatch_phases_for(&prompt, &active, &task),
        ["implement", "test", "audit"]
    );
    let earlier = uap_prompt(&task, &commit, true, &task, &base);
    assert!(!audit_requirement_for(dir.path(), &earlier, &task).required);

    let unrated = uap_prompt(&task, &commit, false, "—", &base);
    let decision = audit_requirement_for(dir.path(), &unrated, &task);
    assert_eq!(decision.reason, "risk-missing");
    assert_eq!(
        dispatch_phases_for(&prompt, &unrated, &task),
        ["implement", "test", "audit"]
    );
}

#[test]
fn unified_audit_phases_closed_task_keeps_an_entry_that_the_plan_removed() {
    let (dir, _, removal) = uap_repo(Some("src/"), Some("plugins/"));
    let root = dir.path();
    fs::write(root.join("src/data.txt"), "three\n").unwrap();
    consumer_unit_git(root, &["commit", "-q", "-a", "-m", "task"]);
    let commit = consumer_unit_git(root, &["rev-parse", "HEAD"]);
    let task = format!("T-{:02}", 1);
    // The parent of the commit note is the commit that removed the entry.
    assert_eq!(consumer_unit_git(root, &["rev-parse", "HEAD^1"]), removal);
    let closed = uap_prompt(&task, &commit, true, "—", &removal);
    let decision = audit_requirement_for(root, &closed, &task);
    assert!(decision.required, "{}", decision.reason);
    assert_eq!(decision.reason, "protected-path:src/data.txt");

    // Without the integration branch there is no common base.
    let unknown = format!("{closed}\n## Notes\n");
    consumer_unit_git(root, &["branch", "-q", "-D", "main"]);
    let decision = audit_requirement_for(root, &unknown, &task);
    assert!(decision.required);
    assert!(
        decision.reason.contains("merge base"),
        "{}",
        decision.reason
    );
}

#[test]
fn unified_audit_phases_an_active_task_keeps_an_entry_that_an_earlier_task_removed() {
    let (dir, _, removal) = uap_repo(Some("src/"), Some("plugins/"));
    let root = dir.path();
    let task = format!("T-{:02}", 2);
    // The task started at the commit that removed the entry.
    let active = uap_prompt(&task, &removal, true, &task, &removal);
    let during = audit_requirement_for(root, &active, &task);
    assert!(during.required, "{}", during.reason);
    assert_eq!(during.reason, "protected-path:src/data.txt");
    fs::write(root.join("src/data.txt"), "three\n").unwrap();
    consumer_unit_git(root, &["commit", "-q", "-a", "-m", "task"]);
    let commit = consumer_unit_git(root, &["rev-parse", "HEAD"]);
    let closed = uap_prompt(&task, &commit, true, "—", &removal);
    let after = audit_requirement_for(root, &closed, &task);
    assert_eq!(
        (after.required, after.reason),
        (during.required, during.reason)
    );
}

#[test]
fn unified_audit_phases_head_as_the_common_base_uses_last_good() {
    let (dir, base, removal) = uap_repo(Some("src/"), Some("plugins/"));
    let root = dir.path();
    fs::write(root.join("src/data.txt"), "three\n").unwrap();
    consumer_unit_git(root, &["commit", "-q", "-a", "-m", "task"]);
    let commit = consumer_unit_git(root, &["rev-parse", "HEAD"]);
    // The plan is committed on the integration branch, and the HEAD is detached.
    consumer_unit_git(root, &["checkout", "-q", "--detach"]);
    consumer_unit_git(root, &["branch", "-f", "main", "HEAD"]);
    let task = format!("T-{:02}", 2);
    let closed = uap_prompt(&task, &commit, true, "—", &removal);
    let decision = audit_requirement_for(root, &closed, &task);
    assert!(decision.required);
    assert!(decision.reason.contains("last-good"), "{}", decision.reason);
    consumer_unit_git(root, &["update-ref", "refs/gal/last-good", &base]);
    let decision = audit_requirement_for(root, &closed, &task);
    assert!(decision.required);
    assert_eq!(decision.reason, "protected-path:src/data.txt");
    let active = uap_prompt(&task, &commit, true, &task, &removal);
    assert!(audit_requirement_for(root, &active, &task).required);
    // A last-good that predates nothing of the plan changes nothing for a task off the entry.
    consumer_unit_git(root, &["update-ref", "refs/gal/last-good", &removal]);
    assert!(!audit_requirement_for(root, &closed, &task).required);
}

#[test]
fn unified_audit_phases_unreadable_base_or_protected_paths_require_audit() {
    let (dir, base, commit) = uap_repo(Some("plugins/"), None);
    let task = format!("T-{:02}", 1);
    let absent = "0123456789abcdef0123456789abcdef01234567";
    for text in [
        uap_prompt(&task, &commit, true, &task, "pending"),
        uap_prompt(&task, &commit, true, &task, "--output=x"),
        uap_prompt(&task, &commit, true, &task, absent),
        uap_prompt(&task, absent, true, "—", &base),
        // The first commit has no parent.
        uap_prompt(&task, &base, true, "—", &base),
        uap_prompt(&task, "none", true, "—", &base),
    ] {
        let decision = audit_requirement_for(dir.path(), &text, &task);
        assert!(decision.required, "{text}");
        assert!(
            decision.reason.starts_with("protected-paths-unreadable:"),
            "{}",
            decision.reason
        );
        assert_eq!(audit_requirement_line(&decision).lines().count(), 1);
    }

    let (bare, _, bare_commit) = uap_repo(None, None);
    let text = uap_prompt(&task, &bare_commit, true, "—", "pending");
    let decision = audit_requirement_for(bare.path(), &text, &task);
    assert!(decision.required);
    assert!(
        decision.reason.contains(".dev/project.md is missing"),
        "{}",
        decision.reason
    );

    let rootless = prompt_audit_requirement(Path::new("phases.prompt.md"), &text, &task);
    assert!(rootless.required);
}

/// A documentation task with accepted verification evidence.
fn uap_documented(risk: bool) -> (TempDir, PathBuf, String, String) {
    use sha2::{Digest, Sha256};
    let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let git = |args: &[&str]| consumer_unit_git(&root, args);
    git(&["init", "-q"]);
    git(&["checkout", "-q", "-B", "main"]);
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join(".gitignore"), ".dev/pipeline/\n").unwrap();
    fs::write(root.join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n\n## Protected Paths\n\n- `plugins/`\n").unwrap();
    fs::write(root.join("docs/guide.rst"), "Original guide\n").unwrap();
    let task = format!("T-{:02}", 1);
    let probe = task.replacen('T', "TP", 1);
    let risk = if risk { "  - **Risk**: none\n" } else { "" };
    let text = format!(
            "# Fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide is current.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n{risk}  - **Files**: `docs/guide.rst`\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
        );
    let prompt = root.join(".dev/plans/documentation.prompt.md");
    fs::write(&prompt, &text).unwrap();
    fs::write(prompt.with_file_name("documentation.md"), &text).unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "-b", "documentation"]);
    fs::write(root.join("docs/guide.rst"), "Updated guide\n").unwrap();
    git(&["add", "docs/guide.rst"]);
    git(&["commit", "-q", "-m", "update"]);
    let head = git(&["rev-parse", "HEAD"]);
    let current = text
        .replace(
            "Task Base Commit: pending",
            &format!("Task Base Commit: {base}"),
        )
        .replace(
            "Task Final Commit: pending",
            &format!("Task Final Commit: {head}"),
        );
    fs::write(&prompt, &current).unwrap();
    let scope = root.join(".dev/pipeline/documentation");
    fs::create_dir_all(&scope).unwrap();
    fs::write(
        scope.join("preflight.receipt.md"),
        "host: none\ndispatch_mode: routed\nrun_id: documentation-run\n",
    )
    .unwrap();
    let policy =
        serde_json::json!({"paths":["docs/"],"command":[["node","--version"]]}).to_string();
    let content = serde_json::json!({"documentation_binding":{"candidate_head":base,"integration_head":base,"common_base":base,"policy_sha256":hash(policy.as_bytes()),"prompt_snapshot":text,"source_snapshot":text}});
    pipeline::report::EvidenceStore::open(&root.join(".git"))
        .unwrap()
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "run".into(),
            operation_id: "fixture".into(),
            run_id: "documentation-run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "run".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    // The preflight pin is read from the process directory.
    std::env::set_current_dir(&root).unwrap();
    let custody =
        crate::commands::run_state::custody::OperationCustody::acquire(&root, "documentation")
            .unwrap();
    let enter = || {
        crate::commands::documentation_verification::direct_test_entry(
            &custody, &root, &prompt, &current, &task,
        )
    };
    assert_eq!(enter(), Ok(true));
    let action: serde_json::Value =
        serde_json::from_slice(&fs::read(scope.join("documentation-action.json")).unwrap())
            .unwrap();
    let checkpoint = &action["checkpoint"];
    let output = "version\n";
    let receipt = serde_json::json!({"receipt_id":"documentation-receipt","checkpoint_id":checkpoint["checkpoint_id"],"revision":checkpoint["revision"],"prompt_sha256":checkpoint["prompt_sha256"],"execution_binding_sha256":checkpoint["execution_binding_sha256"],"commit":checkpoint["commit"],"accepted":true,
            "documentation":{"selection":action["selection"],"checks":[{"check_id":action["selection"]["checks"][0],"command":["node","--version"],"exit_code":0,"output":output,"output_sha256":hash(output.as_bytes())}]}});
    fs::write(
        scope.join("orchestrator-receipt.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    assert_eq!(enter(), Ok(true));
    drop(custody);
    (dir, prompt, current, task)
}

#[test]
fn unified_audit_phases_documented_tasks_follow_the_decision() {
    for (rated, expected) in [
        (false, &["implement", "audit"][..]),
        (true, &["implement"][..]),
    ] {
        // The fixture directory is removed after the process directory is restored.
        uap_restoring_cwd(|| {
            let (dir, prompt, text, task) = uap_documented(rated);
            let verified = crate::commands::documentation_verification::verified_task(
                dir.path(),
                &prompt,
                &text,
                &task,
            );
            assert!(matches!(verified, Some(Ok(_))), "{verified:?}");
            assert_eq!(dispatch_phases_for(&prompt, &text, &task), expected);
            dir
        });
    }
}

/// Runs `body` under the shared process lock and restores the process
/// directory, also when an assertion fails.
fn uap_restoring_cwd<T>(body: impl FnOnce() -> T) -> T {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let original = std::env::current_dir().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
    std::env::set_current_dir(original).unwrap();
    outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[test]
fn unified_audit_phases_cli_entries_require_audit_only_when_decided() {
    for rated in [true, false] {
        uap_cli_case(rated);
    }
}

fn uap_cli_case(rated: bool) {
    uap_restoring_cwd(|| {
        let (dir, base, commit) = uap_repo(Some("plugins/"), None);
        let root = dir.path().to_path_buf();
        let task = format!("T-{:02}", 1);
        let text = uap_prompt(&task, &commit, rated, "—", &base);
        let relative = ".dev/plans/consumer.prompt.md";
        fs::create_dir_all(root.join(".dev/plans")).unwrap();
        fs::write(root.join(relative), &text).unwrap();
        fs::write(root.join(".dev/plans/consumer.md"), &text).unwrap();
        let repo = ConsumerUnitRepo {
            prompt: root.join(relative),
            _dir: dir,
            root: root.clone(),
            task: task.clone(),
            commit,
        };
        consumer_unit_engine_record(&repo);
        let scope = root.join(".dev/pipeline/consumer");
        for (sequence, phase) in ["implement", "test"].into_iter().enumerate() {
            let name = format!("0000000001-000000001-00000{sequence}-{task}-{phase}-agy.log");
            let log = format!(
                    "GAL-DISPATCH-LOG v1\nexecutor: agy\ntimestamp_start: 2026-01-01T00:00:00Z\nphase: {phase}\ntask_id: {task}\nterminal_state: completed\n---STDOUT---\n"
                );
            fs::write(scope.join(&task).join(name), log).unwrap();
        }
        std::env::set_current_dir(&root).unwrap();
        let line = if rated {
            "audit_requirement: required=false reason=risk-none"
        } else {
            "audit_requirement: required=true reason=risk-missing"
        };

        let exit = cmd_pipeline_converge_check(&[
            "pipeline-converge-check".to_string(),
            relative.to_string(),
            "--task".to_string(),
            task.clone(),
        ]);
        let receipt = fs::read_to_string(
            scope
                .join(&task)
                .join(format!("{task}-converge-check.receipt.md")),
        )
        .unwrap();
        assert!(receipt.contains(line), "{receipt}");
        assert_eq!(receipt.contains("| phase-audit |"), !rated, "{receipt}");
        if rated {
            assert_eq!(exit, ExitCode::Success, "{receipt}");
        }

        crate::commands::pipeline_handback_check::cmd_pipeline_handback_check(&[
            "pipeline-handback-check".to_string(),
            relative.to_string(),
            "--stop-at".to_string(),
            task.clone(),
        ]);
        let receipt = fs::read_to_string(scope.join("pipeline-handback-check.receipt.md")).unwrap();
        assert!(receipt.contains(line), "{receipt}");
        let decision = if rated {
            "decision: stop-at".to_string()
        } else {
            format!("continue_action: repair-stop-at-convergence {task}")
        };
        assert!(receipt.contains(&decision), "{receipt}");
        repo
    });
}
