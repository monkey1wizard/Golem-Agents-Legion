#[test]
fn prior_proof_validation() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(temp.path())
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    // The removed source worktree stays closed while main holds no association.
    let closures = root.join(".git/gal/archive/v1/closures");
    std::fs::create_dir_all(&closures).unwrap();
    std::fs::write(
        closures.join("prior.json"),
        serde_json::json!({"source_worktree":root.join("removed"),"scope":"closeout",
                "run_id":"closeout-run","boundary":"worktree-remove"})
        .to_string(),
    )
    .unwrap();
    let run = root.join(".git/gal/evidence/v1/closeout-run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join(".closed"), "closed\n").unwrap();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root).unwrap();
    let parsed = parse_args(&[
        ".dev/plans/closeout.prompt.md".into(),
        "--receipt".into(),
        ".dev/pipeline/closeout/finalize-check.receipt.md".into(),
    ])
    .unwrap();
    let written = write_full_gate_receipt(&root, &parsed, "overall: pass\n");
    std::env::set_current_dir(original).unwrap();
    assert!(written.is_ok());
    assert_eq!(std::fs::read_dir(&run).unwrap().count(), 1);
    std::fs::remove_dir_all(&run).unwrap();
    let entries: Vec<_> = std::fs::read_dir(root.join(".git/gal/evidence/v1"))
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    assert!(!entries.is_empty());
    assert!(
        entries.iter().all(|name| name.starts_with("entry-")),
        "{entries:?}"
    );
}
#[test]
fn gate_scope_uses_resolved_target() {
    let captured = crate::commands::report_capture::probe_gate_scope("closed", |scope, receipt| {
        super::cmd_finalize_check(&[
            "finalize-check".into(),
            format!(".dev/plans/{scope}.prompt.md"),
            "--hygiene-only".into(),
            "--receipt".into(),
            receipt.into(),
        ]);
    });
    assert_eq!(captured, [false, true]);

    // The command refuses a closed target first, so the merge step is called directly.
    let captured = crate::commands::report_capture::probe_gate_scope("closed", |scope, receipt| {
        let head = "a".repeat(40);
        let parsed = super::parse_args(&[
            format!(".dev/plans/{scope}.prompt.md"),
            "--integration-merge".into(),
            head.clone(),
            "--receipt".into(),
            receipt.into(),
        ])
        .unwrap();
        let root = std::env::current_dir().unwrap();
        super::integration_merge_command(&root, &parsed, &head, "# Plan\n", b"# Plan\n");
    });
    assert_eq!(captured, [false, true]);
}

#[test]
fn capture_target_policy() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(temp.path())
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let closures = root.join(".git/gal/archive/v1/closures");
    std::fs::create_dir_all(&closures).unwrap();
    std::fs::write(
        closures.join("closed.json"),
        serde_json::json!({"source_worktree":root,"scope":"closed","boundary":"pipeline-clean"})
            .to_string(),
    )
    .unwrap();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root).unwrap();
    // The receipt directory deliberately names another scope than the target.
    let written = ["closed", "open"].map(|scope| {
        let receipt = PathBuf::from(format!(".dev/pipeline/{scope}/preflight.receipt.md"));
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, format!("run_id: {scope}-run\n")).unwrap();
        let parsed = parse_args(&[
            format!(".dev/plans/{scope}.prompt.md"),
            "--receipt".into(),
            format!(".dev/pipeline/elsewhere/{scope}.receipt.md"),
        ])
        .unwrap();
        let written = write_full_gate_receipt(&root, &parsed, "overall: pass\n").is_ok();
        (written, parsed.receipt.is_file())
    });
    std::env::set_current_dir(original).unwrap();
    // Capture refusal for the closed target never changes the receipt write.
    assert_eq!(written, [(true, true), (true, true)]);
    let store = pipeline::report::EvidenceStore::open(&root.join(".git")).unwrap();
    let gates: Vec<_> = std::fs::read_dir(root.join(".git/gal/evidence/v1"))
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("entry-"))
        .flat_map(|entry| {
            store
                .list_page(&entry, None, 256)
                .unwrap()
                .entries
                .into_iter()
                .map(move |item| (entry.clone(), item.record_id))
        })
        .map(|(entry, id)| store.read(&entry, &id).unwrap())
        .filter(|record| record.source_kind == "gate-result")
        .collect();
    assert_eq!(gates.len(), 1);
    assert!(gates[0].content["receipt_path"]
        .as_str()
        .unwrap()
        .ends_with("open.receipt.md"));
}
use super::*;
use crate::commands::format_repair::classify_static_repair;
use crate::commands::report_capture::verify_receipt_envelope;
use tempfile::TempDir;

fn test_receipt_envelope() -> ReceiptEnvelope {
    use super::super::pipeline_execution::binding_path_text;
    use pipeline::support::worktree_root::current_worktree_root;
    let cwd = current_worktree_root().unwrap();
    let executable = std::env::current_exe().unwrap();
    let roots = vec![cwd.clone(), executable.parent().unwrap().to_path_buf()];
    let identity = super::super::pipeline_execution::identify(&cwd, &executable, &roots).unwrap();
    let executable_path = binding_path_text(&identity.executable);
    let executable_sha256 = format!(
        "{:x}",
        sha2::Sha256::digest(std::fs::read(&identity.executable).unwrap())
    );
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: "standalone".to_string(),
        worktree_root: binding_path_text(&identity.worktree),
        executable_path: executable_path.clone(),
        executable_sha256: executable_sha256.clone(),
    };
    ReceiptEnvelope {
        binding_scope: "standalone".to_string(),
        execution_binding_sha256: binding.digest().unwrap(),
        executable_path,
        executable_sha256,
        plan_scope: None,
        coordinator_path: None,
        success_handoff: None,
        rebind: None,
    }
}

#[test]
fn receipt_envelope_rejects_real_mismatch_matrix() {
    let _guard = CwdGuard::enter_current();
    let expected = test_receipt_envelope();
    let valid = render_receipt_envelope(&expected);
    assert!(verify_receipt_envelope(&valid, &expected).is_ok());

    let mut cases = Vec::new();
    let mut changed = expected.clone();
    changed.binding_scope = "coordinator:missing-scope".to_string();
    cases.push(("scope", render_receipt_envelope(&changed)));
    let mut changed = expected.clone();
    changed.execution_binding_sha256 = "0".repeat(64);
    cases.push(("execution digest", render_receipt_envelope(&changed)));
    let mut changed = expected.clone();
    changed.executable_path.push_str("-different");
    cases.push(("executable path", render_receipt_envelope(&changed)));
    let mut changed = expected.clone();
    changed.executable_sha256 = "0".repeat(64);
    cases.push(("executable hash", render_receipt_envelope(&changed)));
    cases.push((
        "malformed envelope",
        "binding_scope: standalone\n".to_string(),
    ));

    let mut changed = expected.clone();
    changed.binding_scope = "coordinator:missing-scope".to_string();
    changed.plan_scope = Some("missing-scope".to_string());
    changed.coordinator_path = Some("/path/that/does/not/exist/coordinator.json".to_string());
    cases.push(("missing coordinator", render_receipt_envelope(&changed)));
    let mut changed = expected.clone();
    changed.binding_scope = "coordinator:missing-scope".to_string();
    changed.plan_scope = Some("wrong-scope".to_string());
    changed.coordinator_path = Some("/path/that/does/not/exist/coordinator.json".to_string());
    cases.push((
        "malformed coordinator scope",
        render_receipt_envelope(&changed),
    ));

    let rejected = cases
        .iter()
        .filter(|(_, candidate)| verify_receipt_envelope(candidate, &expected).is_err())
        .count();
    println!(
            "gate receipt fixtures: planning/refining/prompt/finalize; mismatch variants rejected: {rejected} of {}",
            cases.len()
        );
    assert_eq!(
        rejected,
        cases.len(),
        "every production verifier mismatch must fail"
    );
}

#[test]
fn receipt_envelope_is_bound_to_canonical_worktree() {
    let worktree_a = TempDir::new().unwrap();
    let worktree_b = TempDir::new().unwrap();
    let _guard = CwdGuard::enter(worktree_a.path());

    let expected_a = receipt_envelope(None, None).unwrap();
    let receipt = render_receipt_envelope(&expected_a);
    verify_receipt_envelope(&receipt, &expected_a)
        .expect("receipt must verify against the worktree that created it");

    let mut expected_b = expected_a.clone();
    let worktree_b_path = worktree_b.path().canonicalize().unwrap();
    let worktree_b_root = worktree_b_path.to_string_lossy().replace('\\', "/");
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: expected_b.binding_scope.clone(),
        worktree_root: worktree_b_root,
        executable_path: expected_b.executable_path.clone(),
        executable_sha256: expected_b.executable_sha256.clone(),
    };
    expected_b.execution_binding_sha256 = binding.digest().unwrap();

    assert_ne!(worktree_a.path().canonicalize().unwrap(), worktree_b_path);
    assert!(
        verify_receipt_envelope(&receipt, &expected_b).is_err(),
        "a receipt from worktree A must not verify against worktree B"
    );
}

#[test]
fn coordinator_receipt_verifies_and_rejects_rebind() {
    let temp = TempDir::new().unwrap();
    let _guard = CwdGuard::enter(temp.path());
    let scope = "coordinator:binding-test";
    let worktree = std::env::current_dir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let roots = vec![worktree.clone(), executable.parent().unwrap().to_path_buf()];
    let identity =
        super::super::pipeline_execution::identify(&worktree, &executable, &roots).unwrap();
    let executable_path = identity.executable.to_string_lossy().replace('\\', "/");
    let executable_sha256 = format!(
        "{:x}",
        sha2::Sha256::digest(std::fs::read(&identity.executable).unwrap())
    );
    let make_binding = |hash: String| pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: scope.to_string(),
        worktree_root: identity.worktree.to_string_lossy().replace('\\', "/"),
        executable_path: executable_path.clone(),
        executable_sha256: hash,
    };
    let coordinator_path = temp
        .path()
        .join(".dev/pipeline/binding-test/coordinator.json");
    std::fs::create_dir_all(coordinator_path.parent().unwrap()).unwrap();
    let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
        "binding-test",
        "prompt",
        "T-EV",
        "implement",
    );
    state.execution_binding = Some(make_binding(executable_sha256.clone()));
    std::fs::write(&coordinator_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let expected = receipt_envelope(Some(scope), None).unwrap();
    assert_eq!(expected.binding_scope, scope);
    assert_eq!(expected.plan_scope.as_deref(), Some("binding-test"));
    assert_eq!(
        expected.coordinator_path.as_deref(),
        Some(
            coordinator_path
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
                .as_str()
        )
    );
    let receipt = bind_receipt("overall: pass".to_string(), &expected).unwrap();
    let parsed = pipeline::receipt::parse_receipt_envelope(&receipt).unwrap();
    assert_eq!(
        parsed.execution_binding_sha256,
        expected.execution_binding_sha256
    );
    verify_receipt_envelope(&receipt, &expected).unwrap();

    state.execution_binding = Some(make_binding("f".repeat(64)));
    std::fs::write(&coordinator_path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(
        verify_receipt_envelope(&receipt, &expected).is_err(),
        "rebound coordinator must invalidate old receipt"
    );
}

#[test]
fn guarded_entry_binding_is_accepted_by_coordinator_receipt_envelope() {
    let temp = TempDir::new().unwrap();
    let _guard = CwdGuard::enter(temp.path());
    // The guarded entry binds canonicalized paths, which carry the Windows
    // verbatim prefix; the receipt envelope must still accept them.
    let worktree = std::fs::canonicalize(temp.path()).unwrap();
    let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    let binding = super::super::run_state::run_binding::coordinator_execution_binding(
        "entry-binding",
        &worktree,
        &executable,
    )
    .unwrap();
    assert!(!binding.worktree_root.starts_with("//?/"));
    assert!(!binding.executable_path.starts_with("//?/"));
    let coordinator_path = temp
        .path()
        .join(".dev/pipeline/entry-binding/coordinator.json");
    std::fs::create_dir_all(coordinator_path.parent().unwrap()).unwrap();
    let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
        "entry-binding",
        "prompt",
        "task",
        "implement",
    );
    state.execution_binding = Some(binding.clone());
    std::fs::write(&coordinator_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let expected = receipt_envelope(Some("coordinator:entry-binding"), None)
        .expect("coordinator-bound envelope must accept the guarded entry binding");
    assert_eq!(expected.executable_path, binding.executable_path);
    assert_eq!(expected.execution_binding_sha256, binding.digest().unwrap());
    let receipt = bind_receipt("overall: pass".to_string(), &expected).unwrap();
    verify_receipt_envelope(&receipt, &expected).unwrap();
}

fn outcome(name: &str, state: CheckState) -> CheckOutcome {
    CheckOutcome {
        name: name.to_string(),
        command: None,
        state,
        summary: String::new(),
    }
}

#[test]
fn check_naming_gate_fails_closed_outside_git_repo() {
    // No `git init`: scan_tree cannot prove a clean result and must fail
    // the check, not report a false Pass.
    let tmp = TempDir::new().unwrap();
    let result = check_naming_gate(tmp.path());
    assert_eq!(result.state, CheckState::Fail);
    assert!(
        result.summary.contains("scan failed"),
        "{:?}",
        result.summary
    );
}

#[test]
fn check_naming_gate_fails_a_violation_that_entered_through_a_commit_made_without_the_hook() {
    // A jj commit never runs the git pre-commit hook, so the tree scan is the gate that remains.
    let repo = make_git_repo();
    std::fs::create_dir_all(repo.path().join("crates")).unwrap();
    std::fs::write(
        repo.path().join("crates/clean.rs"),
        "fn clean() {}
",
    )
    .unwrap();
    commit_all(&repo, "clean");
    assert_eq!(check_naming_gate(repo.path()).state, CheckState::Pass);
    let task_id = format!("{}-{}", "T", "01");
    std::fs::write(
        repo.path().join("crates/violation.rs"),
        format!(
            "// {task_id} names a plan task
fn violation() {{}}
"
        ),
    )
    .unwrap();
    commit_all(&repo, "no hook ran");
    let out = check_naming_gate(repo.path());
    assert_eq!(out.state, CheckState::Fail, "{}", out.summary);
    assert!(
        out.summary.contains("1 violation(s) across 1 file(s)"),
        "{}",
        out.summary
    );
}

#[test]
fn empty_receipt_passes_vacuously() {
    let r = Receipt::default();
    assert!(r.passed());
    assert_eq!(r.exit_code(), ExitCode::Success);
}

#[test]
fn all_pass_is_success() {
    let r = Receipt {
        checks: vec![
            outcome("a", CheckState::Pass),
            outcome("b", CheckState::Pass),
        ],
    };
    assert!(r.passed());
    assert_eq!(r.exit_code(), ExitCode::Success);
}

#[test]
fn any_fail_is_nonzero() {
    let r = Receipt {
        checks: vec![
            outcome("a", CheckState::Pass),
            outcome("b", CheckState::Fail),
        ],
    };
    assert!(!r.passed());
    assert_eq!(r.exit_code(), ExitCode::Error);
}

#[test]
fn pass_and_advisory_is_success() {
    let r = Receipt {
        checks: vec![
            outcome("a", CheckState::Pass),
            outcome("b", CheckState::Advisory),
        ],
    };
    assert!(r.passed());
    assert_eq!(r.exit_code(), ExitCode::Success);

    let rendered = render_finalize_receipt(&r, HygieneMode::Full);
    println!("Rendered Pass + Advisory receipt:\n{rendered}");
    assert!(rendered.contains("| b | advisory | — |  |"));
    assert!(rendered.contains("overall: pass"));
}

#[test]
fn fail_plus_advisory_is_fail() {
    let r = Receipt {
        checks: vec![
            outcome("a", CheckState::Fail),
            outcome("b", CheckState::Advisory),
        ],
    };
    assert!(!r.passed());
    assert_eq!(r.exit_code(), ExitCode::Error);

    let rendered = render_finalize_receipt(&r, HygieneMode::Full);
    println!("Rendered Fail + Advisory receipt:\n{rendered}");
    assert!(rendered.contains("overall: fail"));
}

fn repair_context_fixture() -> (TempDir, CwdGuard, PathBuf, Vec<u8>, RepairContext) {
    let temp = TempDir::new().unwrap();
    let guard = CwdGuard::enter(temp.path());
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(temp.path())
        .arg("init")
        .arg("--quiet")
        .status()
        .unwrap();
    assert!(status.success());
    let target = temp.path().join(".dev/plans/sample.prompt.md");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let bytes = b"## Tasks\n\n".to_vec();
    std::fs::write(&target, &bytes).unwrap();
    std::fs::write(target.with_file_name("sample.md"), b"source plan\n").unwrap();
    let context =
        new_repair_context("prompt", "default", &target, &bytes, Some("run-pinned")).unwrap();
    (temp, guard, target, bytes, context)
}

#[test]
fn repair_context_binds_attempt_target_and_preserves_active_run_id() {
    let (_temp, _guard, _target, _bytes, context) = repair_context_fixture();
    assert_ne!(context.attempt_id, "run-pinned");
    assert_eq!(context.active_run_id.as_deref(), Some("run-pinned"));
    assert_eq!(context.targets[0].path, ".dev/plans/sample.prompt.md");
    assert_eq!(context.targets[1].path, ".dev/plans/sample.md");
    validate_repair_context(&context, "prompt", "default").unwrap();
}

#[test]
fn repair_context_rejects_wrong_sha_gate_mode_missing_invocation_and_round() {
    let (_temp, _guard, _target, _bytes, context) = repair_context_fixture();
    assert!(validate_repair_context(&context, "planning", "default").is_err());
    assert!(validate_repair_context(&context, "prompt", "assemble-dry-run").is_err());
    let mut bad = context.clone();
    bad.targets[0].sha256 = "0".repeat(64);
    assert!(validate_repair_context(&bad, "prompt", "default").is_err());
    let mut bad = context.clone();
    bad.attempt_id.clear();
    assert!(validate_repair_context(&bad, "prompt", "default").is_err());
    let mut bad = context.clone();
    bad.round = 3;
    assert!(validate_repair_context(&bad, "prompt", "default").is_err());
}

#[test]
fn static_classifier_maps_only_proven_bom_and_unique_tasks_heading_candidates() {
    let task_id = format!("T-{:02}", 1);
    let check = CheckOutcome {
        name: "tasks-heading".into(),
        command: None,
        state: CheckState::Fail,
        summary: "missing heading".into(),
    };
    let heading = RepairTarget {
        path: "sample.prompt.md".into(),
        sha256: String::new(),
        raw_bytes: format!("# Tasks\n\n- [ ] {task_id}\n").into_bytes(),
    };
    let context = |target: &RepairTarget| RepairContext {
        gate: "prompt".into(),
        mode: "default".into(),
        attempt_id: "attempt".into(),
        round: 0,
        active_run_id: None,
        targets: vec![target.clone()],
        factual_inputs: Vec::new(),
    };
    let root = Path::new(".");
    assert_eq!(
        classify_static_repair(&context(&heading), &check, root),
        Some(("heading-level", "sample.prompt.md"))
    );
    let ambiguous = RepairTarget {
        raw_bytes: b"# Tasks\n## Tasks\n".to_vec(),
        ..heading.clone()
    };
    assert_eq!(
        classify_static_repair(&context(&ambiguous), &check, root),
        None
    );
    let unrelated = CheckOutcome {
        name: "unknown-check".into(),
        ..check
    };
    assert_eq!(
        classify_static_repair(&context(&heading), &unrelated, root),
        None
    );
}

#[test]
fn stale_repair_target_bytes_and_unavailable_context_refuse_authority() {
    let (_temp, _guard, target, _bytes, context) = repair_context_fixture();
    std::fs::write(target, b"## changed\n").unwrap();
    assert!(validate_repair_context(&context, "prompt", "default").is_err());
    let failed = CheckOutcome {
        name: "status-heading".into(),
        command: None,
        state: CheckState::Fail,
        summary: "bad heading".into(),
    };
    let rendered = render_repair_dispositions_with_context(&[failed], None);
    assert!(rendered.contains("status-heading: owner"));
    assert!(rendered.contains("repair_context_authority: none"));
}

#[test]
fn changed_target_after_evaluation_cannot_authorize_repair() {
    let (_temp, _guard, target, evaluated_bytes, _context) = repair_context_fixture();
    let failed = CheckOutcome {
        name: "status-heading".into(),
        command: None,
        state: CheckState::Fail,
        summary: "bad heading".into(),
    };
    std::fs::write(&target, b"## changed after evaluation\n").unwrap();
    let rendered = render_repair_dispositions_for_target(
        &[failed],
        "prompt",
        "default",
        &target,
        &evaluated_bytes,
        Some("run-pinned"),
    );
    assert!(rendered.contains("status-heading: owner"));
    assert!(rendered.contains("repair_context: unavailable"));
}

#[test]
fn stale_sibling_bytes_refuse_repair_context() {
    let (_temp, _guard, target, _bytes, context) = repair_context_fixture();
    std::fs::write(target.with_file_name("sample.md"), b"changed sibling\n").unwrap();
    assert!(validate_repair_context(&context, "prompt", "default").is_err());
}

#[test]
fn invalid_receipt_envelope_remains_a_refusal() {
    let _guard = CwdGuard::enter_current();
    let expected = test_receipt_envelope();
    let mut text = render_receipt_envelope(&expected);
    text = text.replace(&expected.executable_sha256, &"0".repeat(64));
    assert!(verify_receipt_envelope(&text, &expected).is_err());
}

#[test]
fn fail_and_not_run_rows_default_to_owner_without_proven_eligibility() {
    let outcomes = [
        CheckOutcome {
            name: "known-format-candidate".into(),
            command: None,
            state: CheckState::Fail,
            summary: "failed".into(),
        },
        CheckOutcome {
            name: "operational-error".into(),
            command: None,
            state: CheckState::NotRun,
            summary: "not run".into(),
        },
    ];
    let rendered = render_repair_dispositions(&outcomes);
    assert!(rendered.contains("known-format-candidate: owner"));
    assert!(rendered.contains("operational-error: owner"));
    assert!(!rendered.contains("disposition: format"));
}

#[test]
fn advisory_outcomes_never_receive_repair_disposition() {
    let advisory = CheckOutcome {
        name: "bounded-index".into(),
        command: None,
        state: CheckState::Advisory,
        summary: "advice".into(),
    };
    let rendered = render_repair_dispositions(&[advisory]);
    assert!(!rendered.contains("bounded-index: owner"));
    assert!(rendered.is_empty());
}

#[test]
fn not_run_plus_advisory_is_fail() {
    let r = Receipt {
        checks: vec![
            outcome("a", CheckState::NotRun),
            outcome("b", CheckState::Advisory),
        ],
    };
    assert!(!r.passed());
    assert_eq!(r.exit_code(), ExitCode::Error);

    let rendered = render_finalize_receipt(&r, HygieneMode::Full);
    println!("Rendered NotRun + Advisory receipt:\n{rendered}");
    assert!(rendered.contains("overall: fail"));
}

#[test]
fn not_run_never_passes() {
    let r = Receipt {
        checks: vec![outcome("a", CheckState::NotRun)],
    };
    assert!(!r.passed());
    assert_eq!(r.exit_code(), ExitCode::Error);
}

#[test]
fn render_lists_each_check_and_overall() {
    let r = Receipt {
        checks: vec![outcome("commit-existence", CheckState::Pass)],
    };
    let md = render_finalize_receipt(&r, HygieneMode::Full);
    assert!(md.contains("overall: pass"));
    assert!(md.contains("mode: full"));
    assert!(md.contains("commit-existence"));
    assert!(md.contains("| check | state | command | summary |"));
}

#[test]
fn render_finalize_receipt_hygiene_only_mode_line() {
    let r = Receipt {
        checks: vec![outcome("state-bound", CheckState::Fail)],
    };
    let md = render_finalize_receipt(&r, HygieneMode::HygieneOnly);
    assert!(md.contains("overall: fail"));
    assert!(md.contains("mode: hygiene-only"));
}

#[test]
fn parse_requires_target() {
    assert!(parse_args(&[]).is_err());
}

#[test]
fn parse_target_and_receipt() {
    let a = parse_args(&[
        ".dev/plans/x.md".to_string(),
        "--receipt".to_string(),
        "out/r.md".to_string(),
    ])
    .unwrap();
    assert_eq!(a.target, PathBuf::from(".dev/plans/x.md"));
    assert_eq!(a.receipt, PathBuf::from("out/r.md"));
}

#[test]
fn parse_defaults_receipt_under_dev_pipeline_scope() {
    let a = parse_args(&[".dev/plans/x.md".to_string()]).unwrap();
    assert!(a.receipt.ends_with("finalize-check.receipt.md"));
    assert!(a
        .receipt
        .to_string_lossy()
        .replace('\\', "/")
        .contains(".dev/pipeline/x"));
}

#[test]
fn parse_rejects_unknown_option() {
    assert!(parse_args(&["x".to_string(), "--frob".to_string()]).is_err());
}

#[test]
fn parse_defaults_to_full_mode() {
    let a = parse_args(&[".dev/plans/x.md".to_string()]).unwrap();
    assert_eq!(a.mode, HygieneMode::Full);
    assert!(a.receipt.ends_with("finalize-check.receipt.md"));
}

#[test]
fn parse_hygiene_only_flag_switches_mode_and_default_receipt() {
    let a = parse_args(&[".dev/plans/x.md".to_string(), "--hygiene-only".to_string()]).unwrap();
    assert_eq!(a.mode, HygieneMode::HygieneOnly);
    assert!(a.receipt.ends_with("finalize-check.hygiene.receipt.md"));
}

#[test]
fn parse_hygiene_only_with_explicit_receipt_keeps_explicit_path() {
    let a = parse_args(&[
        ".dev/plans/x.md".to_string(),
        "--hygiene-only".to_string(),
        "--receipt".to_string(),
        "out/custom.md".to_string(),
    ])
    .unwrap();
    assert_eq!(a.mode, HygieneMode::HygieneOnly);
    assert_eq!(a.receipt, PathBuf::from("out/custom.md"));
}

#[test]
fn parse_durable_commit_requires_a_value() {
    let result = parse_args(&[
        ".dev/plans/x.md".to_string(),
        "--durable-commit".to_string(),
    ]);
    match result {
        Err(e) => assert!(e.contains("--durable-commit") && e.contains("requires")),
        Ok(_) => panic!("expected an error, mirroring --receipt's missing-value shape"),
    }
}

#[test]
fn parse_durable_commit_populates_args() {
    let a = parse_args(&[
        ".dev/plans/x.md".to_string(),
        "--durable-commit".to_string(),
        "abc123f".to_string(),
    ])
    .unwrap();
    assert_eq!(a.durable_commit, Some("abc123f".to_string()));
}

#[test]
fn full_and_hygiene_only_default_receipt_paths_are_distinct() {
    let target = Path::new(".dev/plans/finalize-scope.prompt.md");
    assert_ne!(
        default_receipt_path(target, HygieneMode::Full),
        default_receipt_path(target, HygieneMode::HygieneOnly)
    );
}

#[test]
fn locate_finds_commands_in_fence() {
    let md = "intro\n\n<!-- gal:authoritative-check -->\n```json\n{ \"command\": [\"cargo test --workspace\", \"cargo clippy --workspace\"] }\n```\n\nmore";
    let cmds = locate_authoritative_commands(md).unwrap();
    assert_eq!(
        cmds,
        vec!["cargo test --workspace", "cargo clippy --workspace"]
    );
}

#[test]
fn locate_returns_none_without_marker() {
    let md = "no marker here\n```json\n{ \"command\": [\"x\"] }\n```\n";
    assert!(locate_authoritative_commands(md).is_none());
}

#[test]
fn locate_returns_none_on_invalid_json() {
    let md = "<!-- gal:authoritative-check -->\n```json\n{ not json }\n```\n";
    assert!(locate_authoritative_commands(md).is_none());
}

#[test]
fn run_command_verbatim_passes_on_exit_zero() {
    let _guard = CwdGuard::enter_current();
    // `cargo --version` exists in the test env, exits 0, and is NOT a nested
    // test run (no `cargo test` recursion).
    let (passed, _summary) = run_command_verbatim("cargo --version");
    assert!(passed);
}

#[test]
fn run_command_verbatim_fails_on_missing_program() {
    let (passed, summary) = run_command_verbatim("definitely-not-a-real-command-xyz123");
    assert!(!passed);
    assert!(summary.contains("spawn_error="));
}

/// A probe for the deadline test below. It acts only when that test starts it by exact name in a
/// directory that holds the marker file, because every other run of the test binary must return
/// at once.
#[test]
fn deadline_probe_beats() {
    let wanted = "commands::finalize_check::tests::deadline_probe_beats";
    if !std::path::Path::new("heartbeat-probe").is_file()
        || !std::env::args().any(|argument| argument == wanted)
    {
        return;
    }
    for beat in 0..150 {
        std::fs::write("heartbeat", beat.to_string()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[test]
fn non_test_command_times_out_as_failure() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("heartbeat-probe"), "").unwrap();
    let program = std::env::current_exe().unwrap().display().to_string();
    assert!(!program.contains(char::is_whitespace), "{program}");
    let command = format!(
        "{program} --exact commands::finalize_check::tests::deadline_probe_beats \
             --nocapture"
    );
    let _guard = CwdGuard::enter(tmp.path());

    let started = std::time::Instant::now();
    let run = capture_command_run(&command, Some(std::time::Duration::from_secs(2)));
    let elapsed = started.elapsed();

    let summary = command_run_summary(&run);
    assert!(!run.passed, "{summary}");
    assert!(elapsed.as_secs() < 10, "{elapsed:?}");
    assert!(summary.starts_with("timeout: "), "{summary}");
    assert!(summary.contains("deadline of 2 seconds"), "{summary}");
    let heartbeat = tmp.path().join("heartbeat");
    let at_return = std::fs::read_to_string(&heartbeat).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(std::fs::read_to_string(&heartbeat).unwrap(), at_return);
}

#[test]
fn non_test_command_within_the_deadline_keeps_its_result() {
    let _guard = CwdGuard::enter_current();
    for (command, passes) in [
        ("git --version", true),
        ("git definitely-not-a-subcommand", false),
    ] {
        let mut words = command.split_whitespace();
        let direct = std::process::Command::new(words.next().unwrap())
            .args(words)
            .output()
            .unwrap();
        let code = direct.status.code().unwrap();
        let run = capture_command_run(command, command_deadline(command));
        assert_eq!(run.passed, passes, "{command}");
        assert_eq!(run.stdout, direct.stdout, "{command}");
        assert_eq!(run.stderr, direct.stderr, "{command}");
        assert_eq!(run.status, Ok(code.to_string()), "{command}");
        let summary = command_run_summary(&run);
        let expected = format!("exit_status={code}; stdout_bytes={};", direct.stdout.len());
        assert!(summary.starts_with(&expected), "{summary}");
        let stderr_bytes = format!("stderr_bytes={};", direct.stderr.len());
        assert!(summary.contains(&stderr_bytes), "{summary}");
    }
}

#[test]
fn non_test_command_classifies_compile_commands() {
    for command in [
        "cargo clippy --workspace",
        "cargo build",
        "cargo check -p gal-cli",
        "rtk cargo clippy --workspace",
        "rtk cargo build",
        "rtk cargo check",
    ] {
        assert!(is_compile_command(command), "{command}");
        assert_eq!(command_deadline(command), None, "{command}");
    }
    for command in [
        "cargo fmt --check",
        "rtk cargo fmt --check",
        "node tools/writing/check.mjs --required",
    ] {
        assert!(!is_compile_command(command), "{command}");
        let deadline = command_deadline(command).map(|limit| limit.as_secs());
        assert_eq!(deadline, Some(300), "{command}");
    }
    let _guard = CwdGuard::enter_current();
    // A compile command records its duration. `--help` compiles nothing.
    let (passed, summary) = run_command_verbatim("cargo check --help");
    assert!(passed, "{summary}");
    assert!(summary.contains("; duration_ms="), "{summary}");
}

#[test]
fn check_authoritative_not_run_when_fence_absent() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".dev")).unwrap();
    std::fs::write(
        tmp.path().join(".dev").join("project.md"),
        "# no fence here\n",
    )
    .unwrap();
    let outcomes = check_authoritative(tmp.path());
    let auth = outcomes
        .iter()
        .find(|o| o.name == "authoritative-command")
        .unwrap();
    assert_eq!(auth.state, CheckState::NotRun);
}

#[test]
fn init_template_authoritative_check_fence() {
    // `run_init_repo` resolves the checkout source from the process CWD.
    // Serialize with tests that temporarily change CWD so this assertion
    // does not race with another module's fixture setup.
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = make_git_repo();
    let opts = crate::init_repo::InitRepoOptions {
        target_path: tmp.path().to_path_buf(),
        project_name: Some("test-project".to_string()),
        blank: false,
    };
    crate::init_repo::run_init_repo(&opts).unwrap();
    let project_md_path = tmp.path().join(".dev").join("project.md");
    let project_md = std::fs::read_to_string(&project_md_path).unwrap();

    let cmds = locate_authoritative_commands(&project_md)
        .expect("init template authoritative-check fence parses to one bracketed placeholder");
    assert_eq!(
        cmds.len(),
        1,
        "init template authoritative-check fence parses to one bracketed placeholder"
    );

    let cmd = &cmds[0];
    let first_token = cmd
        .split_whitespace()
        .next()
        .expect("authoritative check command must have at least one whitespace token");
    assert!(
            first_token.starts_with('['),
            "first whitespace token of authoritative check placeholder command must start with '[': {cmd}"
        );

    let outcomes = check_authoritative(tmp.path());
    let auth = outcomes
        .iter()
        .find(|o| o.name == "authoritative-command")
        .expect("authoritative-command outcome missing");

    assert_eq!(
        auth.state,
        CheckState::Fail,
        "authoritative check placeholder command must fail execution"
    );
    assert!(
        auth.summary.starts_with("spawn_error="),
        "authoritative check summary must start with spawn_error=: {}",
        auth.summary
    );
    assert_eq!(
        auth.command.as_deref(),
        Some(cmd.as_str()),
        "authoritative check outcome command must carry placeholder verbatim"
    );
}

// Compose plan-task IDs at runtime — never hardcode `T-NN` literals in source
// (naming-gate provenance rule: plan-task IDs belong only in .dev).
fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

#[test]
fn checked_task_ids_collects_x_only() {
    let txt = format!(
        "## Tasks\n\n- [x] {} — a\n- [ ] {} — b\n- [x] {} — c *(abc)*\n\n## Test Plan\n",
        tid(1),
        tid(2),
        tid(3)
    );
    let ids = checked_task_ids(&txt);
    assert!(ids.contains(&tid(1)) && ids.contains(&tid(3)) && !ids.contains(&tid(2)));
}

#[test]
fn three_surface_fails_on_disagreement() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".dev").join("plans")).unwrap();
    std::fs::write(
        tmp.path().join(".dev").join("plans").join("demo.md"),
        format!("## Tasks\n\n- [x] {} — a\n- [ ] {} — b\n", tid(1), tid(2)),
    )
    .unwrap();
    let prompt_path = tmp.path().join("demo.prompt.md");
    // second id checked in prompt but not source → disagreement
    let prompt_text = format!("## Tasks\n\n- [x] {} — a\n- [x] {} — b\n", tid(1), tid(2));
    let out = check_three_surface(&prompt_path, &prompt_text, tmp.path());
    assert_eq!(out.state, CheckState::Fail);
    assert!(out.summary.contains(&tid(2)));
}

#[test]
fn sync_idempotency_passes_when_adapters_stable() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("CLAUDE.md"), "stable content\n").unwrap();
    let out = check_sync_idempotency(tmp.path(), || {
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: vec![crate::gal::render::AdapterCandidate {
                path: "CLAUDE.md".to_string(),
                content: "stable content\n".to_string(),
            }],
            conditional_layers: None,
        })
    });
    assert_eq!(out.state, CheckState::Pass);
    assert!(out.summary.contains("in-sync=1"));
}

#[test]
fn sync_idempotency_fails_when_adapter_changes_between_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let counter = std::cell::Cell::new(0u32);
    // candidate render nondeterminism: returns different candidate on second render
    let out = check_sync_idempotency(tmp.path(), || {
        let n = counter.get();
        counter.set(n + 1);
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: vec![crate::gal::render::AdapterCandidate {
                path: "CLAUDE.md".to_string(),
                content: format!("v{n}\n"),
            }],
            conditional_layers: None,
        })
    });
    assert_eq!(out.state, CheckState::Fail);
    assert!(out.summary.contains("non-idempotent"));
}

#[test]
fn sync_idempotency_no_adapters_is_benign() {
    let tmp = tempfile::tempdir().unwrap();
    // Candidate returns roots but disk is empty -> reported as absent-on-disk, check passes
    let out = check_sync_idempotency(tmp.path(), || {
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: vec![crate::gal::render::AdapterCandidate {
                path: "CLAUDE.md".to_string(),
                content: "rendered content\n".to_string(),
            }],
            conditional_layers: None,
        })
    });
    assert_eq!(out.state, CheckState::Pass);
    assert!(out.summary.contains("absent-on-disk=1"));
}

#[test]
fn sync_idempotency_fails_when_a_conditional_layer_changes_between_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let counter = std::cell::Cell::new(0u32);
    let out = check_sync_idempotency(tmp.path(), || {
        let n = counter.get();
        counter.set(n + 1);
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: vec![],
            conditional_layers: Some([
                crate::gal::render::AdapterCandidate {
                    path: ".agents/rules/rust.md".to_string(),
                    content: format!("v{n}\n"),
                },
                crate::gal::render::AdapterCandidate {
                    path: ".claude/rules/rust.md".to_string(),
                    content: "stable\n".to_string(),
                },
            ]),
        })
    });
    assert_eq!(
        out.state,
        CheckState::Fail,
        "a changed conditional layer must fail idempotency even with all roots stable, got {out:?}"
    );
    assert!(out.summary.contains("non-idempotent"));
}

#[test]
fn sync_idempotency_passes_when_the_full_adapter_inventory_is_stable() {
    let tmp = tempfile::tempdir().unwrap();
    let mut root_candidates = Vec::new();
    for root in crate::gal::render::REPO_ADAPTER_ROOTS {
        let p = tmp.path().join(root);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, format!("{root} content\n")).unwrap();
        root_candidates.push(crate::gal::render::AdapterCandidate {
            path: (*root).to_string(),
            content: format!("{root} content\n"),
        });
    }
    let mut layer_candidates = Vec::new();
    for layer in crate::gal::render::REPO_ADAPTER_CONDITIONAL_LAYERS {
        let p = tmp.path().join(layer);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("{layer} content\n")).unwrap();
        layer_candidates.push(crate::gal::render::AdapterCandidate {
            path: (*layer).to_string(),
            content: format!("{layer} content\n"),
        });
    }

    let out = check_sync_idempotency(tmp.path(), || {
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: root_candidates.clone(),
            conditional_layers: Some([layer_candidates[0].clone(), layer_candidates[1].clone()]),
        })
    });
    assert_eq!(out.state, CheckState::Pass);
    let expected = crate::gal::render::REPO_ADAPTER_ROOTS.len()
        + crate::gal::render::REPO_ADAPTER_CONDITIONAL_LAYERS.len();
    assert!(
        out.summary.contains(&format!("in-sync={expected}")),
        "expected the summary to count all {expected} present paths, got {:?}",
        out.summary
    );
}

#[test]
fn sync_idempotency_fails_closed_on_candidate_render_error() {
    let tmp = tempfile::tempdir().unwrap();
    // Candidate render error must fail check_sync_idempotency closed.
    // Today check_sync_idempotency only inspects on-disk snapshots and passes when unchanged,
    // ignoring candidate render errors.
    let out = check_sync_idempotency(tmp.path(), || {
        Err(crate::gal::render::AdapterError::Message(
            "candidate render error".to_string(),
        ))
    });
    assert_eq!(
        out.state,
        CheckState::Fail,
        "sync-idempotency must fail closed on a candidate render error"
    );
}

#[test]
fn sync_idempotency_fails_when_candidate_renders_differ() {
    let tmp = tempfile::tempdir().unwrap();
    // When two candidate renders differ in memory (without mutating disk),
    // check_sync_idempotency must detect candidate divergence and fail.
    // Today check_sync_idempotency compares disk snapshots, so non-mutating candidate divergence passes.
    let counter = std::cell::Cell::new(0u32);
    let out = check_sync_idempotency(tmp.path(), || {
        let n = counter.get();
        counter.set(n + 1);
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: vec![crate::gal::render::AdapterCandidate {
                path: "CLAUDE.md".to_string(),
                content: format!("v{n}\n"),
            }],
            conditional_layers: None,
        })
    });
    assert_eq!(
        out.state,
        CheckState::Fail,
        "sync-idempotency must fail when two candidate renders differ"
    );
}

#[test]
fn sync_idempotency_filter_personalized_counts_correctly() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join(".gitattributes"),
        "CLAUDE.md filter=gal-config\nAGENTS.md filter=gal-config\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("CLAUDE.md"), "local personalized\n").unwrap();
    std::fs::write(tmp.path().join("AGENTS.md"), "local personalized\n").unwrap();
    std::fs::write(tmp.path().join("GEMINI.md"), "unfiltered drifted\n").unwrap();

    let out = check_sync_idempotency(tmp.path(), || {
        Ok(crate::gal::render::RenderedAdapters {
            root_candidates: vec![
                crate::gal::render::AdapterCandidate {
                    path: "CLAUDE.md".to_string(),
                    content: "rendered template\n".to_string(),
                },
                crate::gal::render::AdapterCandidate {
                    path: "AGENTS.md".to_string(),
                    content: "rendered template\n".to_string(),
                },
                crate::gal::render::AdapterCandidate {
                    path: "GEMINI.md".to_string(),
                    content: "rendered template\n".to_string(),
                },
            ],
            conditional_layers: None,
        })
    });
    assert_eq!(out.state, CheckState::Pass);
    assert!(out.summary.contains("filter-personalized=2"));
    assert!(out.summary.contains("drifted=1"));
}

/// Hermetic git repo on `main` with an identity configured (needed for a real commit).
fn make_git_repo() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_str().unwrap();
    std::process::Command::new("git")
        .args(["init", "-b", "main", root])
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["-C", root, "config", "user.email", "t@t"])
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["-C", root, "config", "user.name", "t"])
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["-C", root, "config", "commit.gpgsign", "false"])
        .output()
        .unwrap();
    tmp
}

/// Stage and commit everything in `tmp`, returning the new commit's short hash.
fn commit_all(tmp: &TempDir, msg: &str) -> String {
    let root = tmp.path().to_str().unwrap();
    std::process::Command::new("git")
        .args(["-C", root, "add", "-A"])
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["-C", root, "commit", "-m", msg])
        .output()
        .unwrap();
    let out = std::process::Command::new("git")
        .args(["-C", root, "rev-parse", "--short", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn mode_detect_real_detached_linked_worktree_is_pass() {
    let repo = make_git_repo();
    std::fs::write(repo.path().join("f.txt"), "x").unwrap();
    commit_all(&repo, "seed");
    let root = repo.path().to_str().unwrap();
    let linked = repo.path().join("linked");
    let linked_str = linked.to_str().unwrap();
    let added = std::process::Command::new("git")
        .args(["-C", root, "worktree", "add", "--detach", linked_str])
        .output()
        .unwrap();
    assert!(added.status.success());
    let out = check_finalize_mode(&linked);
    assert_eq!(out.state, CheckState::Pass);
    assert_eq!(out.summary, "worktree (detached HEAD)");
}

/// A repository whose HEAD is detached one commit ahead of `main`, the git state of a jj
/// working copy after `jj commit`.
fn detached_ahead_of_main() -> TempDir {
    let repo = make_git_repo();
    std::fs::write(repo.path().join("f.txt"), "x").unwrap();
    commit_all(&repo, "seed");
    let root = repo.path().to_str().unwrap();
    for args in [&["branch", "-M", "main"][..], &["checkout", "--detach"][..]] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
    }
    std::fs::write(repo.path().join("g.txt"), "y").unwrap();
    commit_all(&repo, "feature");
    repo
}

#[test]
fn mode_detect_a_jj_default_workspace_ahead_of_main_is_refused() {
    let repo = detached_ahead_of_main();
    std::fs::create_dir(repo.path().join(".jj")).unwrap();
    let out = check_finalize_mode(repo.path());
    assert_eq!(out.state, CheckState::Fail, "{}", out.summary);
    assert!(
        out.summary
            .contains("jj default workspace with commits that main does not have"),
        "{}",
        out.summary
    );
}

#[test]
fn mode_detect_without_jj_a_detached_head_ahead_of_main_keeps_the_git_failure() {
    let repo = detached_ahead_of_main();
    let out = check_finalize_mode(repo.path());
    assert_eq!(out.state, CheckState::Fail);
    assert!(
        out.summary.contains("not at the tip of main or master"),
        "{}",
        out.summary
    );
}

#[test]
fn mode_detect_real_detached_main_tree_is_already_on_main() {
    let repo = make_git_repo();
    std::fs::write(repo.path().join("f.txt"), "x").unwrap();
    commit_all(&repo, "seed");
    let root = repo.path().to_str().unwrap();
    let detached = std::process::Command::new("git")
        .args(["-C", root, "checkout", "--detach"])
        .output()
        .unwrap();
    assert!(detached.status.success());
    let out = check_finalize_mode(repo.path());
    assert_eq!(out.state, CheckState::Pass);
    assert_eq!(out.summary, "already-on-main");
}

#[test]
fn durable_layer_commit_reachable_hash_is_pass() {
    let repo = make_git_repo();
    std::fs::write(repo.path().join("f.txt"), "x").unwrap();
    let hash = commit_all(&repo, "seed");
    let out = check_durable_layer_commit(Some(&hash), repo.path());
    assert_eq!(out.state, CheckState::Pass);
    assert_eq!(out.summary, format!("exists: {hash}"));
}

#[test]
fn durable_layer_commit_supplied_hash_wins_over_any_task_line_note() {
    // A plan carrying an `- [x]` commit note is in scope but never passed
    // to `check_durable_layer_commit` (no `plan_text` parameter exists on
    // this signature) — proves the `next_back()` scrape is deleted, not
    // merely shadowed.
    let repo = make_git_repo();
    std::fs::write(repo.path().join("f.txt"), "x").unwrap();
    let real_hash = commit_all(&repo, "seed");
    let _unrelated_plan_with_note =
        format!("- [x] {} — done. *(0000000deadbeef0000000)*\n", tid(1));
    let out = check_durable_layer_commit(Some(&real_hash), repo.path());
    assert_eq!(out.state, CheckState::Pass);
    assert_eq!(out.summary, format!("exists: {real_hash}"));
}

#[test]
fn durable_layer_commit_no_hash_supplied_is_not_run() {
    let out = check_durable_layer_commit(None, Path::new("."));
    assert_eq!(out.state, CheckState::NotRun);
    assert_eq!(out.summary, "not supplied");
}

#[test]
fn durable_layer_commit_bogus_hash_is_fail() {
    let out = check_durable_layer_commit(Some("0000000deadbeef0000000"), Path::new("."));
    assert_eq!(out.state, CheckState::Fail);
    assert!(out.summary.starts_with("missing:"));
}

#[test]
fn durable_layer_commit_summary_has_no_delete_language() {
    for supplied in [None, Some("0000000aaabbbccddee0")] {
        let out = check_durable_layer_commit(supplied, Path::new("."));
        assert!(
            !out.summary.contains("delet"),
            "summary must not mention delete"
        );
        assert!(
            !out.summary.contains("authoriz"),
            "summary must not mention authorize"
        );
    }
}

/// Writes `<tmp>/.dev/plans/demo.prompt.md` with a fixed two-requirement
/// `## Requirements` block and the given `## Review Results` body glued on
/// underneath, returning the prompt's path.
fn write_prompt_with_review(tmp: &TempDir, review_body: &str) -> PathBuf {
    let plans_dir = tmp.path().join(".dev").join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    let text = format!(
        "## Requirements\n\n\
             - [ ] R1 — first requirement\n\
             - [x] R2 — second requirement\n\n\
             ## Review Results\n\n\
             {review_body}\n"
    );
    let path = plans_dir.join("demo.prompt.md");
    std::fs::write(&path, text).unwrap();
    path
}

/// Writes a one-file `crates/` tree under `tmp` declaring `fn <name>() {}`,
/// so `citation_resolves(tmp.path(), name)` finds it via `grep_exists`'s
/// `fn {name}` needle.
fn write_resolvable_fn(tmp: &TempDir, name: &str) {
    let dir = tmp.path().join("crates").join("fake").join("src");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.rs"), format!("fn {name}() {{}}\n")).unwrap();
}

/// A complete, valid Finalize Review body: one row per requirement, every
/// cell in one of the three forms with non-empty text, no L1 `N/A`, one
/// `Review Independence:` line, and an L1 test name (`probe_one_behavior`)
/// that `write_resolvable_fn` makes resolvable.
const VALID_REVIEW_BODY: &str = "### Finalize Review 2026-09-07\n\n\
        | Requirement | L1 | L2 | L3 | L4 |\n\
        | --- | --- | --- | --- | --- |\n\
        | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
        | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
        - FINDING-001 (LOW, blocking: no): cosmetic nit.\n\n\
        Review Independence: full\n";

#[test]
fn finalize_review_shape_passes_valid_fixture() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let prompt = write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
}

/// Places `body` in a prompt and records it as a dispatched review.
fn dispatched_review(tmp: &TempDir, body: &str) -> PathBuf {
    write_resolvable_fn(tmp, "probe_one_behavior");
    let prompt = write_prompt_with_review(tmp, body);
    let text = std::fs::read_to_string(&prompt).unwrap();
    publish_review_approval(tmp.path(), &prompt, "binding", body.as_bytes(), &text).unwrap();
    prompt
}

fn full_review_body() -> String {
    VALID_REVIEW_BODY.to_string()
}

#[test]
fn landing_approval_passes_an_approving_dispatched_review() {
    let tmp = TempDir::new().unwrap();
    let prompt = dispatched_review(&tmp, &full_review_body());
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            tmp.path()
                .join(".dev/pipeline/demo/finalize-review/review-approval.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(record["landing_approval"], true);
    assert_eq!(record["verdict"], "approve");
    assert_eq!(record["selection_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(record["review_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn landing_approval_refuses_a_fail_cell_and_a_blocking_finding() {
    for body in [
        full_review_body().replace("PASS — see hunk", "FAIL — missing behavior"),
        full_review_body().replace("blocking: no", "blocking: yes"),
        full_review_body().replace("blocking: no", "**blocking:** yes"),
    ] {
        let tmp = TempDir::new().unwrap();
        let prompt = dispatched_review(&tmp, &body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Fail, "summary: {}", out.summary);
        assert!(out.summary.contains("did not approve"), "{}", out.summary);
    }
}

#[test]
fn landing_approval_requires_the_record_of_a_dispatched_receipt() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let prompt = write_prompt_with_review(&tmp, &full_review_body());
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    let directory = tmp.path().join(".dev/pipeline/demo/finalize-review");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("finalize-review.receipt.md"), "review").unwrap();
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Fail, "summary: {}", out.summary);
    assert!(out.summary.contains("unavailable"), "{}", out.summary);
}

#[test]
fn landing_approval_rejects_a_blocking_dispatched_review() {
    let tmp = TempDir::new().unwrap();
    let body = VALID_REVIEW_BODY.replace("blocking: no", "blocking: yes");
    let prompt = dispatched_review(&tmp, &body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Fail, "summary: {}", out.summary);
    assert!(out.summary.contains("did not approve"), "{}", out.summary);
}

#[test]
fn finalize_review_documentation_l1_requires_current_diff_and_command_output() {
    let tmp = TempDir::new().unwrap();
    let evidence = "diff docs/guide.rst and `node --version` output v24";
    let body = VALID_REVIEW_BODY
        .replace("`probe_one_behavior` proves it", evidence)
        .replace("see hunk", evidence);
    let prompt = write_prompt_with_review(&tmp, &body);
    let task = format!("T-{:02}", 1);
    let text = format!("{}\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| content-check | documentation | Inspect the guide | {task} |\n", std::fs::read_to_string(&prompt).unwrap());
    std::fs::write(tmp.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n").unwrap();
    assert_eq!(
        evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any).state,
        CheckState::Pass
    );
    for missing in ["diff", "node --version", "output"] {
        let result = evaluate_finalize_review_text(
            &text.replace(missing, "omitted"),
            tmp.path(),
            ReviewIndependenceRule::Any,
        );
        assert_eq!(
            result.state,
            CheckState::Fail,
            "{missing}: {}",
            result.summary
        );
    }
}

#[test]
fn finalize_review_documentation_l1_reads_the_recorded_documentation_commands() {
    let tmp = TempDir::new().unwrap();
    let evidence = "diff docs/guide.rst and `node --version` output v24";
    let body = VALID_REVIEW_BODY
        .replace("`probe_one_behavior` proves it", evidence)
        .replace("see hunk", evidence);
    let prompt = write_prompt_with_review(&tmp, &body);
    let task = format!("T-{:02}", 1);
    let text = format!("{}\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| content-check | documentation | Inspect the guide | {task} |\n", std::fs::read_to_string(&prompt).unwrap());
    let evaluate = |text: &str, selected: &[String]| {
        evaluate_finalize_review_for_selection(
            text,
            tmp.path(),
            ReviewIndependenceRule::Any,
            Some(selected),
        )
    };
    let selected = vec!["node --version".to_string()];
    let project = tmp.path().join(".dev/project.md");
    let other = "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"doc-extra --check\"]}}\n```\n";
    for config in [Some(other), None] {
        match config {
            Some(config) => {
                std::fs::create_dir_all(project.parent().unwrap()).unwrap();
                std::fs::write(&project, config).unwrap();
            }
            None => std::fs::remove_file(&project).unwrap(),
        }
        let out = evaluate(&text, &selected);
        assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
        for missing in ["diff", "node --version", "output"] {
            let out = evaluate(&text.replace(missing, "omitted"), &selected);
            assert_eq!(out.state, CheckState::Fail, "{missing}: {}", out.summary);
            assert!(
                out.summary.contains("the output in the evidence view"),
                "{}",
                out.summary
            );
        }
        // An empty list requires only the two words.
        let out = evaluate(&text.replace("node --version", "omitted"), &[]);
        assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
        for missing in ["diff", "output"] {
            let out = evaluate(&text.replace(missing, "omitted"), &[]);
            assert_eq!(out.state, CheckState::Fail, "{missing}: {}", out.summary);
        }
    }
}

/// A program command outside the recorded documentation list is not required.
#[test]
fn finalize_review_documentation_l1_requires_only_selected_commands() {
    let tmp = TempDir::new().unwrap();
    let evidence = "diff docs/guide.rst and `node --version` output v24";
    let body = VALID_REVIEW_BODY
        .replace("`probe_one_behavior` proves it", evidence)
        .replace("see hunk", evidence);
    let prompt = write_prompt_with_review(&tmp, &body);
    let task = format!("T-{:02}", 1);
    let text = format!("{}\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| content-check | documentation | Inspect the guide | {task} |\n", std::fs::read_to_string(&prompt).unwrap());
    std::fs::write(&prompt, &text).unwrap();
    std::fs::write(tmp.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\",\"node --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\",\"doc-extra --check\"]}}\n```\n").unwrap();
    let program = vec!["node --version".to_string()];
    let documentation = vec![
        "node --version".to_string(),
        "doc-extra --check".to_string(),
    ];
    let evaluate = |selected: Option<&[String]>| {
        evaluate_finalize_review_for_selection(
            &text,
            tmp.path(),
            ReviewIndependenceRule::Any,
            selected,
        )
    };
    let out = evaluate(Some(&program));
    assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
    assert_eq!(evaluate(Some(&documentation)).state, CheckState::Fail);
    assert_eq!(evaluate(None).state, CheckState::Fail);

    // Hygiene-only mode reads the binding the full-mode receipt recorded.
    assert_eq!(
        check_finalize_review_shape(&prompt, tmp.path()).state,
        CheckState::Fail
    );
    let receipt = default_receipt_path(&prompt, HygieneMode::Full).unwrap();
    let receipt = tmp.path().join(receipt);
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    let write_binding = |binding: serde_json::Value| {
        std::fs::write(
            &receipt,
            format!("| verification-selection | pass | — | {binding} |\n"),
        )
        .unwrap();
    };
    // A row without the field yields no value, so the config decides.
    write_binding(serde_json::json!({"route":"program","commands":program}));
    assert_eq!(recorded_selection_commands(tmp.path(), &prompt), None);
    assert_eq!(
        check_finalize_review_shape(&prompt, tmp.path()).state,
        CheckState::Fail
    );
    write_binding(serde_json::json!({
        "route":"program",
        "commands":["git --version","node --version"],
        "documentation_commands":program,
    }));
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
}

#[test]
fn finalize_review_shape_rejects_a_bare_na_cell() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(
        out.state,
        CheckState::Fail,
        "finalize-review-shape rejects a bare N/A cell"
    );
}

#[test]
fn finalize_review_shape_rejects_a_bare_pass_cell() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(
        out.state,
        CheckState::Fail,
        "finalize-review-shape rejects a bare PASS cell"
    );
}

#[test]
fn finalize_review_shape_rejects_l1_na_with_reason() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | N/A — no observable behaviour | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Fail);
    assert!(
        out.summary.contains("R2"),
        "fail summary names the offending row: {}",
        out.summary
    );
}

#[test]
fn finalize_review_shape_rejects_an_all_na_row() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | N/A — no observable behaviour | N/A — removal only | N/A — nothing wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Fail);
    assert!(
        out.summary.contains("R2"),
        "fail summary names the offending row: {}",
        out.summary
    );
}

#[test]
fn finalize_review_shape_rejects_a_row_count_short_by_one() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(
        out.state,
        CheckState::Fail,
        "table has 1 row against 2 requirements"
    );
}

#[test]
fn finalize_review_shape_rejects_two_finalize_review_headings() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n\n\
            ### Finalize Review 2026-09-08\n\n\
            duplicate heading, re-review\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(
        out.state,
        CheckState::Fail,
        "two ### Finalize Review headings must fail"
    );
}

#[test]
fn finalize_review_shape_rejects_a_missing_review_independence_line() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(
        out.state,
        CheckState::Fail,
        "missing Review Independence: line must fail"
    );
}

#[test]
fn finalize_review_shape_rejects_an_unresolvable_l1_test_name() {
    let tmp = TempDir::new().unwrap();
    // Deliberately do not write any `crates/` tree entry for this name.
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `nonexistent_probe_fn` proves it | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    std::fs::create_dir_all(tmp.path().join("crates")).unwrap();
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(
        out.state,
        CheckState::Fail,
        "unresolvable L1 test name must fail"
    );
    assert!(
        out.summary.contains("nonexistent_probe_fn"),
        "fail summary names the unresolvable token: {}",
        out.summary
    );
}

#[test]
fn finalize_review_shape_rejects_a_source_plan_target_with_no_sibling_prompt() {
    let tmp = TempDir::new().unwrap();
    let plans_dir = tmp.path().join(".dev").join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    let plan_path = plans_dir.join("demo.md");
    std::fs::write(&plan_path, "## Requirements\n\n- [ ] R1 — x\n").unwrap();
    // No sibling demo.prompt.md is written.
    let out = check_finalize_review_shape(&plan_path, tmp.path());
    assert_eq!(out.state, CheckState::Fail);
    assert!(
        out.summary.contains("demo.prompt.md"),
        "fail summary names the missing sibling prompt path: {}",
        out.summary
    );
}

#[test]
fn finalize_review_shape_passes_an_l1_path_token_without_resolving_it() {
    let tmp = TempDir::new().unwrap();
    // No `probe_one_behavior` fn is written; if the path token were
    // resolved as a test name this would incorrectly fail.
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `crates/cli/src/x.rs:12` shows the hunk | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    std::fs::create_dir_all(tmp.path().join("crates")).unwrap();
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
}

#[test]
fn finalize_review_shape_passes_an_l1_prose_token_without_underscore() {
    let tmp = TempDir::new().unwrap();
    // No `holistic` fn is written; a prose token without `_` must never be
    // resolved as a test name, matching or missing.
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — the review is `holistic` here | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    std::fs::create_dir_all(tmp.path().join("crates")).unwrap();
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
}

#[test]
fn finalize_review_shape_skips_resolution_with_no_crates_tree() {
    let tmp = TempDir::new().unwrap();
    // tmp.path() has no `crates/` directory at all. `nonexistent_probe_fn`
    // would fail resolution if it ran, but resolution must be skipped.
    let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `nonexistent_probe_fn` proves it | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: full\n";
    let prompt = write_prompt_with_review(&tmp, body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    assert!(
        out.summary.contains("skipped: no crates/ tree"),
        "pass summary must note the skipped resolution: {}",
        out.summary
    );
}

/// Review fixtures the hygiene checker and the in-memory validator must judge alike.
fn parity_fixtures() -> Vec<(&'static str, String, bool)> {
    let table = "| Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n";
    vec![
            (
                "valid",
                format!("### Finalize Review 2026-09-07\n\n{table}Review Independence: full\n"),
                true,
            ),
            (
                "manual L1 evidence without a citation",
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — reviewed by hand against the diff | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
                 | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
                 Review Independence: full\n"
                    .to_string(),
                true,
            ),
            (
                "bare PASS cell",
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
                 | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
                 Review Independence: full\n"
                    .to_string(),
                false,
            ),
            (
                "unresolvable citation",
                format!(
                    "### Finalize Review 2026-09-07\n\n{}Review Independence: full\n",
                    table.replace("probe_one_behavior", "missing_probe_name")
                ),
                false,
            ),
            (
                "duplicate independence line",
                format!(
                    "### Finalize Review 2026-09-07\n\n{table}Review Independence: full\nReview Independence: full\n"
                ),
                false,
            ),
        ]
}

fn prompt_text_with_review(review_body: &str) -> String {
    format!(
        "## Requirements\n\n\
             - [ ] R1 — first requirement\n\
             - [x] R2 — second requirement\n\n\
             ## Review Results\n\n\
             {review_body}\n"
    )
}

#[test]
fn candidate_text_validator_and_hygiene_checker_judge_the_same_fixtures_alike() {
    for with_crates in [true, false] {
        for (label, body, expect_pass_with_crates) in parity_fixtures() {
            let tmp = TempDir::new().unwrap();
            if with_crates {
                write_resolvable_fn(&tmp, "probe_one_behavior");
            }
            let text = prompt_text_with_review(&body);
            let prompt = write_prompt_with_review(&tmp, &body);
            let from_file = check_finalize_review_shape(&prompt, tmp.path());
            let from_text =
                evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any);
            assert_eq!(
                (from_file.state.clone(), from_file.summary.clone()),
                (from_text.state.clone(), from_text.summary.clone()),
                "{label} (crates tree: {with_crates}): file and text paths must agree"
            );
            // Without a crates tree citations are not resolved, so only the
            // unresolvable-citation fixture changes its verdict.
            let expected = if label == "unresolvable citation" && !with_crates {
                true
            } else {
                expect_pass_with_crates
            };
            assert_eq!(
                from_text.state == CheckState::Pass,
                expected,
                "{label} (crates tree: {with_crates}): {}",
                from_text.summary
            );
        }
    }
}

#[test]
fn dispatched_independence_rule_requires_the_literal_full() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
    let make = |value: &str| {
        prompt_text_with_review(&format!(
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — `probe_one_behavior` proves it | PASS — ok | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\
                 | R2 | PASS — see hunk | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\n\
                 Review Independence: {value}\n"
            ))
    };
    let strict = |text: &str| {
        evaluate_finalize_review_text(text, tmp.path(), ReviewIndependenceRule::MustBeFull)
    };
    assert_eq!(strict(&make("full")).state, CheckState::Pass);
    for wrong in ["DEGRADED_SAME_RUNTIME", "full-ish", "FULL", ""] {
        let out = strict(&make(wrong));
        assert_eq!(out.state, CheckState::Fail, "value {wrong:?} must fail");
        assert!(out.summary.contains("full"), "{}", out.summary);
    }
}

#[test]
fn review_independence_rejects_degraded_same_runtime() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
    let body = VALID_REVIEW_BODY.replace(
        "Review Independence: full",
        "Review Independence: DEGRADED_SAME_RUNTIME",
    );
    let text = prompt_text_with_review(&body);
    let out = evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any);
    assert_eq!(out.state, CheckState::Fail, "{}", out.summary);
    assert!(out.summary.contains("retired"), "{}", out.summary);
}

#[test]
fn host_subagent_independence_rule_requires_its_literal_marker() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
    let make = |value: &str| {
        prompt_text_with_review(&format!(
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — `probe_one_behavior` proves it | PASS — ok | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\
                 | R2 | PASS — see hunk | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\n\
                 Review Independence: {value}\n"
            ))
    };
    let strict = |text: &str| {
        evaluate_finalize_review_text(text, tmp.path(), ReviewIndependenceRule::MustBeHostSubagent)
    };
    assert_eq!(
        strict(&make("DEGRADED_HOST_SUBAGENT")).state,
        CheckState::Pass
    );
    for wrong in ["full", "DEGRADED_SAME_RUNTIME"] {
        assert_eq!(strict(&make(wrong)).state, CheckState::Fail, "{wrong}");
    }
}

#[test]
fn l4_wire_contract_is_shared_across_independence_modes() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    for (rule, marker) in [
        (ReviewIndependenceRule::Any, "full"),
        (ReviewIndependenceRule::MustBeFull, "full"),
        (
            ReviewIndependenceRule::MustBeHostSubagent,
            "DEGRADED_HOST_SUBAGENT",
        ),
    ] {
        let body = VALID_REVIEW_BODY.replace(
            "Review Independence: full",
            &format!("Review Independence: {marker}"),
        );
        let text = prompt_text_with_review(&body);
        write_prompt_with_review(&tmp, &body);
        let out = evaluate_finalize_review_text(&text, tmp.path(), rule);
        assert_eq!(out.state, CheckState::Pass, "{rule:?}: {}", out.summary);
    }
}

#[test]
fn l4_wire_contract_rejects_invalid_results_and_locations() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let valid = r#"{"new-trust-boundaries":{"result":"pass","reason":"reviewed","evidence":[".dev/plans/demo.prompt.md:1"]},"guard-preservation":{"result":"pass","reason":"preserved","evidence":[".dev/plans/demo.prompt.md:1"]}}"#;
    let not_applicable = valid.replace("\"pass\"", "\"not-applicable\"");
    let cases = [
        ("false token", "PASS", valid.replace("\"pass\"", "false")),
        (
            "unknown result",
            "PASS",
            valid.replace("\"pass\"", "\"unknown\""),
        ),
        (
            "not-run result",
            "PASS",
            valid.replace("\"pass\"", "\"not-run\""),
        ),
        ("empty reason", "PASS", valid.replace("reviewed", "")),
        ("N/A with a passing inner result", "N/A", valid.to_string()),
        (
            "PASS overriding two not-applicable results",
            "PASS",
            not_applicable.clone(),
        ),
        (
            "N/A with only one not-applicable result",
            "N/A",
            valid.replace("\"pass\"", "\"not-applicable\"").replacen(
                "\"not-applicable\"",
                "\"pass\"",
                1,
            ),
        ),
        (
            "duplicate location",
            "PASS",
            valid.replace(
                "[\".dev/plans/demo.prompt.md:1\"]",
                "[\".dev/plans/demo.prompt.md:1\",\".dev/plans/demo.prompt.md:1\"]",
            ),
        ),
        (
            "escaping location",
            "PASS",
            valid.replace(".dev/plans/demo.prompt.md:1", "../outside.md:1"),
        ),
        (
            "missing line",
            "PASS",
            valid.replace(
                ".dev/plans/demo.prompt.md:1",
                ".dev/plans/demo.prompt.md:999",
            ),
        ),
    ];
    for (label, outer, json) in cases {
        let text = prompt_text_with_review(&format!(
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | {outer} — {json} |\n\n\
                 Review Independence: full\n"
            ));
        write_prompt_with_review(
            &tmp,
            &format!(
                "{}",
                text.split("### Finalize Review 2026-09-07\n\n")
                    .nth(1)
                    .unwrap()
            ),
        );
        let out = evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any);
        assert_eq!(out.state, CheckState::Fail, "{label}: {}", out.summary);
    }
}

#[test]
fn authoritative_review_command_joins_declared_commands_and_rejects_unusable_ones() {
    let fence =
        |json: &str| format!("intro\n<!-- gal:authoritative-check -->\n```json\n{json}\n```\n");
    assert_eq!(
        pipeline::doc_config::authoritative_review_command(&fence(
            r#"{"command":["cargo test","cargo fmt --check"]}"#
        ))
        .unwrap(),
        "cargo test && cargo fmt --check"
    );
    assert!(pipeline::doc_config::authoritative_review_command("no fence here").is_err());
    assert!(
        pipeline::doc_config::authoritative_review_command(&fence(r#"{"command":[]}"#)).is_err()
    );
    assert!(
        pipeline::doc_config::authoritative_review_command(&fence(r#"{"command":["  "]}"#))
            .is_err()
    );
    assert!(pipeline::doc_config::authoritative_review_command(&fence(
        r#"{"command":["echo `x`"]}"#
    ))
    .is_err());
    assert!(
        pipeline::doc_config::authoritative_review_command(&fence(r#"{"command":["a\nb"]}"#))
            .is_err()
    );
}

/// Holds the binary-wide `ENV_GUARD` for as long as the process CWD is
/// switched, and restores the original CWD on drop — including when an
/// assertion fails partway through — before releasing the lock.
///
/// `cargo test` runs one binary's tests as threads inside a single
/// process, and `cmd_finalize_check` resolves its repo root from the
/// process CWD. Without the shared lock, a CWD-mutating test in another
/// module restores its own directory mid-run, so this test's receipt lands
/// outside its `TempDir` and every row is computed against the wrong root.
struct CwdGuard {
    original: PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}
impl CwdGuard {
    fn enter(dir: &Path) -> Self {
        // A panicking test poisons the lock; the CWD invariant is restored
        // by that test's own Drop, so the poison carries no state to honour.
        let lock = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir).unwrap();
        Self {
            original,
            _lock: lock,
        }
    }
    /// Reads the current directory only after holding the shared lock.
    fn enter_current() -> Self {
        let lock = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        Self {
            original,
            _lock: lock,
        }
    }
}
impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original);
    }
}

#[test]
fn hygiene_only_row_inventory_adds_finalize_review_shape() {
    let tmp = TempDir::new().unwrap();
    let plans_dir = tmp.path().join(".dev").join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    std::fs::write(
        plans_dir.join("demo.prompt.md"),
        "## Requirements\n\n- [ ] R1 — x\n\n## Review Results\n\nNot started.\n",
    )
    .unwrap();

    let _guard = CwdGuard::enter(tmp.path());

    let args = vec![
        "finalize-check".to_string(),
        ".dev/plans/demo.prompt.md".to_string(),
        "--hygiene-only".to_string(),
        "--receipt".to_string(),
        "out/finalize.hygiene.receipt.md".to_string(),
    ];
    let _ = cmd_finalize_check(&args);

    let receipt_text =
        std::fs::read_to_string(tmp.path().join("out/finalize.hygiene.receipt.md")).unwrap();
    let names: Vec<String> = receipt_text
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| check ") && !l.starts_with("| --- "))
        .map(|l| split_md_row(l)[0].clone())
        .collect();

    assert_eq!(
            names,
            vec![
                "project-source-doc-existence".to_string(),
                "project-md-bound".to_string(),
                "state-bound".to_string(),
                "finalize-review-shape".to_string(),
                "durable-layer-commit".to_string(),
                "working-tree-clean".to_string(),
            ],
            "hygiene-only row inventory must be today's rows plus finalize-review-shape and nothing else, in receipt text:\n{receipt_text}"
        );
}

/// Minimal fixture: a canonical execution prompt plus the `.dev/project.md`
/// and `.dev/state.md` full-mode row emission reads. `with_gal_core`
/// controls whether `plugins/gal-core/` exists, which gates the
/// gal-source-repo-scoped rows (`contract-roster-parity`,
/// `doc-link-resolution`).
fn write_full_mode_fixture(tmp: &TempDir, with_gal_core: bool) {
    let plans_dir = tmp.path().join(".dev").join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    std::fs::write(
        plans_dir.join("demo.prompt.md"),
        "## Requirements\n\n- [ ] R1 — x\n\n## Review Results\n\nNot started.\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join(".dev").join("project.md"), "# Project\n").unwrap();
    std::fs::write(tmp.path().join(".dev").join("state.md"), "# State\n").unwrap();
    if with_gal_core {
        std::fs::create_dir_all(tmp.path().join("plugins").join("gal-core")).unwrap();
    }
}

/// Runs `cmd_finalize_check` in full mode against `tmp` (as CWD) and
/// returns the receipt's ordered `name` column.
fn full_mode_row_names(tmp: &TempDir) -> Vec<String> {
    let _guard = CwdGuard::enter(tmp.path());

    let args = vec![
        "finalize-check".to_string(),
        ".dev/plans/demo.prompt.md".to_string(),
        "--receipt".to_string(),
        "out/finalize.receipt.md".to_string(),
    ];
    let _ = cmd_finalize_check(&args);

    let receipt_text = std::fs::read_to_string(tmp.path().join("out/finalize.receipt.md")).unwrap();
    receipt_text
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| check ") && !l.starts_with("| --- "))
        .map(|l| split_md_row(l)[0].clone())
        .collect()
}

/// Locks the full-mode row inventory to the repo-level rows only:
/// with `plugins/gal-core/` present, the nine rows from
/// `check_authoritative` (`authoritative-command`, `naming-gate`),
/// `check_sync_idempotency`, `check_finalize_mode`, and the four
/// repo-hygiene rows plus `working-tree-clean`; without it, the same list
/// minus the two gal-source-repo-scoped rows. Full mode carries no
/// per-task rows — those checks were orphaned dead code and were removed.
#[test]
fn full_mode_row_inventory_matches_repo_shape() {
    let with_core = TempDir::new().unwrap();
    write_full_mode_fixture(&with_core, true);
    let names_with_core = full_mode_row_names(&with_core);
    assert_eq!(
        names_with_core,
        vec![
            "authoritative-command".to_string(),
            "naming-gate".to_string(),
            "sync-idempotency".to_string(),
            "finalize-mode".to_string(),
            "project-source-doc-existence".to_string(),
            "project-md-bound".to_string(),
            "state-bound".to_string(),
            "contract-roster-parity".to_string(),
            "doc-link-resolution".to_string(),
            "working-tree-clean".to_string(),
        ],
        "full mode emits exactly the repo-level rows"
    );

    let without_core = TempDir::new().unwrap();
    write_full_mode_fixture(&without_core, false);
    let names_without_core = full_mode_row_names(&without_core);
    assert_eq!(
        names_without_core,
        vec![
            "authoritative-command".to_string(),
            "naming-gate".to_string(),
            "sync-idempotency".to_string(),
            "finalize-mode".to_string(),
            "project-source-doc-existence".to_string(),
            "project-md-bound".to_string(),
            "state-bound".to_string(),
            "working-tree-clean".to_string(),
        ],
        "full mode emits exactly the repo-level rows"
    );
}

#[test]
fn finalize_review_shape_on_a_source_plan_target_nominates_the_prompt_sibling() {
    let temp = TempDir::new().unwrap();
    let _guard = CwdGuard::enter(temp.path());
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(temp.path())
        .args(["init", "--quiet"])
        .status()
        .unwrap();
    assert!(status.success());
    let requirement = format!("R{}", 1);
    let prompt_bytes = format!(
            "## Requirements\n\n- [ ] {requirement} — probe requirement\n\n## Review Results\n\n### Finalize Review 2026-10-27\n\n| Requirement | L1 | L2 | L3 | L4 |\n| - - | --- | --- | --- | --- |\n| {requirement} | PASS — hunk and probe | PASS — file | PASS — wired | PASS — {{\"new-trust-boundaries\":{{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/sample.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/sample.prompt.md:1\"]}}}} |\n\nReview Independence: full\n"
        )
        .into_bytes();
    let source = temp.path().join(".dev/plans/sample.md");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, b"# Source plan\n").unwrap();
    std::fs::write(source.with_file_name("sample.prompt.md"), &prompt_bytes).unwrap();
    let root = temp.path().canonicalize().unwrap();

    let check = check_finalize_review_shape(&source, &root);
    assert_eq!(check.state, CheckState::Fail, "{}", check.summary);
    let rendered = render_repair_dispositions_for_target(
        std::slice::from_ref(&check),
        "finalize",
        "hygiene-only",
        &source,
        b"# Source plan\n",
        None,
    );
    let prompt = ".dev/plans/sample.prompt.md";
    let declaration = pipeline::repair_catalog::format_disposition_line(
        FINALIZE_REVIEW_SHAPE_CHECK,
        "table-shape",
        prompt,
    );
    assert!(
        rendered.lines().any(|line| line == declaration),
        "{rendered}"
    );
    let attempt = rendered
        .lines()
        .find_map(|line| line.strip_prefix("gate_attempt_id: "))
        .unwrap();
    super::super::format_repair::helper_accepts(
        &rendered,
        "table-shape",
        "finalize",
        "hygiene-only",
        attempt,
        prompt,
        &prompt_bytes,
        &root,
    )
    .unwrap();
}

const UNIFIED_REVIEW_PROMPT: &str = ".dev/plans/review.prompt.md";

struct UnifiedReview {
    temp: TempDir,
}

impl UnifiedReview {
    fn unified_review_root(&self) -> &Path {
        self.temp.path()
    }

    fn unified_review_prompt(&self) -> PathBuf {
        self.temp.path().join(UNIFIED_REVIEW_PROMPT)
    }

    fn unified_review_git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(self.temp.path())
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
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn unified_review_write(&self, path: &str, text: &str) {
        let target = self.temp.path().join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, text).unwrap();
    }

    fn unified_review_commit(&self) -> String {
        self.unified_review_git(&["add", "-A"]);
        self.unified_review_git(&["commit", "-q", "--allow-empty", "-m", "change"]);
        self.unified_review_git(&["rev-parse", "HEAD"])
    }

    fn unified_review_load(&self, prompt_text: &str, head: &str) -> Option<ReviewClaims> {
        review_claims_load(
            self.unified_review_root(),
            &self.unified_review_prompt(),
            prompt_text,
            head,
        )
        .unwrap()
    }

    fn unified_review_rounds(&self) -> Vec<serde_json::Value> {
        super::super::finalize_scope::rounds_ledger_values(
            self.unified_review_root(),
            &self.unified_review_prompt(),
        )
        .unwrap()
    }

    /// Places the receipt of a review as the dispatcher does and records it.
    fn unified_review_place(&self, claims: &ReviewClaims, receipt: &str) -> String {
        let payload = claims.review_claims_payload(receipt).unwrap();
        let rendered = pipeline::task_spec::render_finalize_review_writeback(
            b"## Review Results\n",
            payload.as_bytes(),
        )
        .unwrap();
        let rendered = String::from_utf8(rendered).unwrap();
        claims.review_claims_record(&rendered).unwrap();
        rendered
    }
}

/// A one-package workspace whose claims table has a row for a unit test, a row with a
/// rationale and a row for an integration test.
fn unified_review_repo() -> (UnifiedReview, String) {
    let repo = UnifiedReview {
        temp: TempDir::new().unwrap(),
    };
    repo.unified_review_git(&["init", "-q"]);
    repo.unified_review_write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    repo.unified_review_write(
        "crates/core/Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.unified_review_write("crates/core/src/lib.rs", "pub mod count;\n");
    repo.unified_review_write(
        "crates/core/src/count.rs",
        &["#[test]\n", "fn", " counts() {}\n"].concat(),
    );
    repo.unified_review_write(
        "crates/core/tests/list.rs",
        &["#[test]\n", "fn", " lists() {}\n"].concat(),
    );
    repo.unified_review_write("crates/core/src/pipe.rs", "// pipe\n");
    repo.unified_review_write("crates/core/src/report.rs", "// report\n");
    repo.unified_review_write(
            ".dev/plans/review.claims.md",
            "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n\
             | C1 | README.md:1-1 | The tool counts rows. | crates/core/src/lib.rs | test: core count::counts |\n\
             | C2 | README.md:2-2 | A blocking: yes finding stops \\| fail — it. | crates/core/src/pipe.rs | rationale: a design reason |\n\
             | C3 | README.md:3-3 | The tool lists reports. | crates/core/src/report.rs | test: core lists |\n",
        );
    repo.unified_review_write(UNIFIED_REVIEW_PROMPT, "## Review Results\n");
    repo.unified_review_write(".gitignore", "Cargo.lock\ntarget/\n.dev/pipeline/\n");
    repo.unified_review_write(".dev/project.md", &unified_review_project("git --version"));
    repo.unified_review_write(
            "README.md",
            "The tool counts rows.\nA blocking: yes finding stops | fail — it.\nThe tool lists reports.\n",
        );
    let head = repo.unified_review_commit();
    (repo, head)
}

/// A project index whose authoritative command is `command`.
fn unified_review_project(command: &str) -> String {
    format!(
            "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{{\"command\":[\"{command}\"]}}\n```\n"
        )
}

/// Runs the finalize gate tests at HEAD and returns the round and the unit commands.
fn unified_review_gate(repo: &UnifiedReview) -> (Option<u32>, Vec<String>, bool) {
    let (root, prompt) = (repo.unified_review_root(), repo.unified_review_prompt());
    let (selection, planned) = super::super::documentation_verification::select_finalize_planned(
        root,
        &prompt,
        "## Review Results\n",
        None,
    )
    .unwrap();
    assert_eq!(selection.test_blocker, None);
    let planned = planned.unwrap();
    let commands = planned.unit_commands();
    let launches = !planned.launches_nothing();
    let rows = super::super::finalize_scope::run_planned_tests(root, &prompt, planned);
    assert!(
        rows.iter().all(|row| row.state == CheckState::Pass),
        "{rows:?}"
    );
    (selection.round, commands, launches)
}

#[test]
fn unified_review_a_revision_fix_is_tested_before_the_next_review_is_recorded() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (repo, _) = unified_review_repo();
    repo.unified_review_git(&["branch", "-M", "main"]);
    repo.unified_review_git(&["checkout", "-q", "-b", "feature"]);
    repo.unified_review_write(
        ".dev/project.md",
        &unified_review_project("cargo test --workspace"),
    );
    // A changed test body selects that test, unlike a changed comment.
    let write_test = |body: &str| {
        repo.unified_review_write(
            "crates/core/src/count.rs",
            &["#[test]\n", "fn", " counts() { ", body, " }\n"].concat(),
        );
    };
    write_test("let _first = 1;");
    let gate = repo.unified_review_commit();
    let (round, _, _) = unified_review_gate(&repo);
    assert_eq!(round, Some(1));
    let claims = repo
        .unified_review_load("## Review Results\n", &gate)
        .unwrap();
    let revised = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[
                ("C1", "PASS", &gate),
                ("C2", "FAIL", &gate),
                ("C3", "PASS", &gate),
            ],
            "",
        ),
    );
    assert_eq!(
        repo.unified_review_rounds()[0]["review"]["verdict"],
        "REVISE"
    );

    // The fix is committed and reviewed again before the gate ran at its HEAD.
    write_test("let _fixed = 2;");
    let fixed = repo.unified_review_commit();
    let claims = repo.unified_review_load(&revised, &fixed).unwrap();
    let receipt = unified_review_receipt(&[("C1", "PASS", &fixed), ("C2", "PASS", &fixed)], "");
    let error = claims.review_claims_payload(&receipt).unwrap_err();
    assert!(
        error.contains("run full-mode gal finalize-check"),
        "{error}"
    );
    let error = claims.review_claims_record(&revised).unwrap_err();
    assert!(
        error.contains("run full-mode gal finalize-check"),
        "{error}"
    );
    assert_eq!(repo.unified_review_rounds().len(), 1);

    // The gate selects the fix diff in a new round instead of replaying an empty one.
    let (round, commands, launches) = unified_review_gate(&repo);
    assert_eq!(round, Some(2));
    assert!(launches);
    assert!(
        commands.iter().any(|command| command.contains("count::")),
        "{commands:?}"
    );
    // A new review loads its claims again, and the gate answer is read once for each load.
    let claims = repo.unified_review_load(&revised, &fixed).unwrap();
    let placed = repo.unified_review_place(&claims, &receipt);
    let rounds = repo.unified_review_rounds();
    assert_eq!(rounds.len(), 2, "{rounds:?}");
    assert_eq!(rounds[1]["review"]["verdict"], "PASS");
    assert!(!rounds[1]["units"].as_array().unwrap().is_empty());

    // The gate selects nothing for a state change, so the review opens that round.
    repo.unified_review_write(".dev/state.md", "state\n");
    let state = repo.unified_review_commit();
    let claims = repo.unified_review_load(&placed, &state).unwrap();
    claims.review_claims_record(&placed).unwrap();
    let rounds = repo.unified_review_rounds();
    assert_eq!(rounds.len(), 3, "{rounds:?}");
    assert_eq!(rounds[2]["head"], state.as_str());
    assert_eq!(rounds[2]["toolchain"], "");
}

/// A review receipt with the verdict table rows `(ID, Verdict, Commit)`.
fn unified_review_receipt(rows: &[(&str, &str, &str)], finding: &str) -> String {
    let mut table = String::new();
    if !rows.is_empty() {
        table.push_str("| ID | Verdict | Commit |\n| --- | --- | --- |\n");
        for (id, verdict, commit) in rows {
            table.push_str(&format!("| {id} | {verdict} | {commit} |\n"));
        }
    }
    format!(
            "### Finalize Review 2026-12-01\n\n| Requirement | L1 |\n| --- | --- |\n| R1 | PASS |\n\n{table}\n{finding}\n\nReview Independence: full\n"
        )
}

fn unified_review_needing(claims: Option<ReviewClaims>) -> Vec<String> {
    claims.unwrap().needing
}

#[test]
fn unified_review_a_plan_without_a_claims_table_is_unchanged() {
    let (repo, _) = unified_review_repo();
    std::fs::remove_file(
        repo.unified_review_root()
            .join(".dev/plans/review.claims.md"),
    )
    .unwrap();
    let head = repo.unified_review_commit();
    assert!(repo.unified_review_load("", &head).is_none());
    let complete = review_claims_complete(
        repo.unified_review_root(),
        &repo.unified_review_prompt(),
        "",
    );
    assert_eq!(complete, Ok(()));
}

#[test]
fn unified_review_changed_paths_start_at_the_last_reviewed_round() {
    let (repo, first) = unified_review_repo();
    let claims = repo.unified_review_load("", &first).unwrap();
    assert_eq!(claims.needing, ["C1", "C2", "C3"]);
    let instruction = claims.review_claims_instruction();
    assert!(
        instruction.contains("| C1 |")
            && instruction.contains("| C3 |")
            && instruction.contains(&first),
        "{instruction}"
    );
    let placed = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[
                ("C1", "PASS", &first),
                ("C2", "PASS", &first),
                ("C3", "PASS", &first),
            ],
            "",
        ),
    );
    assert!(
        !placed.contains("| ID | Verdict | Commit |")
            && placed.contains("| ID | Claim | Code | Proof | Verdict | Commit |"),
        "{placed}"
    );
    let rounds = repo.unified_review_rounds();
    assert_eq!(rounds.len(), 1, "{rounds:?}");
    assert_eq!(rounds[0]["head"], first.as_str());
    assert_eq!(rounds[0]["review"]["verdict"], "PASS");

    // A test file changes before a round without a review, and nothing changes after it.
    repo.unified_review_write(
        "crates/core/tests/list.rs",
        &["#[test]\n", "fn", " lists() { }\n"].concat(),
    );
    let second = repo.unified_review_commit();
    let third = repo.unified_review_commit();
    let ledger = super::super::finalize_scope::rounds_ledger_resolve(
        repo.unified_review_root(),
        &repo.unified_review_prompt(),
        None,
    )
    .unwrap()
    .path;
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
    let mut unreviewed = value["rounds"][0].clone();
    unreviewed.as_object_mut().unwrap().remove("review");
    unreviewed["round"] = 2.into();
    unreviewed["head"] = second.clone().into();
    value["rounds"].as_array_mut().unwrap().push(unreviewed);
    std::fs::write(&ledger, value.to_string()).unwrap();
    let claims = repo.unified_review_load(&placed, &third).unwrap();
    assert_eq!(claims.needing, ["C3"]);
    let instruction = claims.review_claims_instruction();
    assert!(
        instruction.contains("| C3 |")
            && !instruction.contains("| C1 |")
            && !instruction.contains("| C2 |")
            && !instruction.contains("PASS |")
            && instruction.contains("other 2 claims row(s)"),
        "{instruction}"
    );
    let replaced = repo.unified_review_place(
        &claims,
        &unified_review_receipt(&[("C3", "PASS", &third)], ""),
    );
    assert!(
        replaced.contains(&format!("| PASS | {first} |"))
            && replaced.contains(&format!("| PASS | {third} |")),
        "{replaced}"
    );

    // A changed code file and a changed unit test file select their rows.
    repo.unified_review_write("crates/core/src/pipe.rs", "// changed\n");
    repo.unified_review_write(
        "crates/core/src/count.rs",
        &["#[test]\n", "fn", " counts() { }\n"].concat(),
    );
    let fourth = repo.unified_review_commit();
    assert_eq!(
        unified_review_needing(repo.unified_review_load(&replaced, &fourth)),
        ["C1", "C2"]
    );
}

#[test]
fn unified_review_a_row_whose_code_names_no_file_is_compared_again() {
    let (repo, _) = unified_review_repo();
    let table = std::fs::read_to_string(
        repo.unified_review_root()
            .join(".dev/plans/review.claims.md"),
    )
    .unwrap()
    .replace("| crates/core/src/report.rs |", "| the report list |");
    repo.unified_review_write(".dev/plans/review.claims.md", &table);
    let first = repo.unified_review_commit();
    let claims = repo.unified_review_load("", &first).unwrap();
    let placed = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[
                ("C1", "PASS", &first),
                ("C2", "PASS", &first),
                ("C3", "PASS", &first),
            ],
            "",
        ),
    );
    let later = repo.unified_review_commit();
    assert_eq!(
        unified_review_needing(repo.unified_review_load(&placed, &later)),
        ["C3"]
    );
}

#[test]
fn unified_review_a_failed_row_stays_in_the_spec_and_in_the_ledger() {
    let (repo, first) = unified_review_repo();
    let claims = repo.unified_review_load("", &first).unwrap();
    let placed = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[
                ("C1", "PASS", &first),
                ("C2", "FAIL", &first),
                ("C3", "PASS", &first),
            ],
            "",
        ),
    );
    assert!(!review_approves_landing(&placed), "{placed}");
    let rounds = repo.unified_review_rounds();
    assert_eq!(
        rounds[0]["review"],
        serde_json::json!({"verdict":"REVISE","unresolved":["C2"],"head":first})
    );
    let second = repo.unified_review_commit();
    let claims = repo.unified_review_load(&placed, &second).unwrap();
    assert_eq!(claims.needing, ["C2"]);
    // A passing table does not approve a blocking finding.
    let blocked = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[("C2", "PASS", &second)],
            "- FINDING-001 (HIGH, blocking: yes): broken.",
        ),
    );
    assert!(!review_approves_landing(&blocked), "{blocked}");
    let rounds = repo.unified_review_rounds();
    assert_eq!(rounds.len(), 2, "{rounds:?}");
    assert_eq!(
        rounds[1]["review"],
        serde_json::json!({"verdict":"REVISE","unresolved":[],"head":second})
    );
    // The phrases that a claim quotes are no finding.
    let approved = blocked.replace("blocking: yes): broken", "blocking: no): fixed");
    assert!(review_approves_landing(&approved), "{approved}");
}

#[test]
fn unified_review_a_missing_or_wrong_row_is_a_format_error() {
    let (repo, head) = unified_review_repo();
    let claims = repo.unified_review_load("", &head).unwrap();
    let full = [
        ("C1", "PASS", head.as_str()),
        ("C2", "PASS", head.as_str()),
        ("C3", "PASS", head.as_str()),
    ];
    let with = |row: usize, value: (&'static str, &'static str, &str)| {
        let mut rows: Vec<(&str, &str, &str)> = full.to_vec();
        rows[row] = value;
        unified_review_receipt(&rows, "")
    };
    let twice = unified_review_receipt(&full, "| ID | Verdict | Commit |");
    let written = unified_review_receipt(&full, "| ID | Claim | Code | Proof | Verdict | Commit |");
    for (receipt, expected) in [
        (unified_review_receipt(&full[..2], ""), "verdict for C3"),
        (unified_review_receipt(&[], ""), "verdict for C1, C2, C3"),
        (with(1, ("C2", "N/A", &head)), "not PASS or FAIL"),
        (with(1, ("C2", "pass", &head)), "not PASS or FAIL"),
        (with(2, ("C3", "PASS", "abc")), "not the reviewed HEAD"),
        (with(2, ("C9", "PASS", &head)), "not asked for"),
        (with(2, ("C1", "PASS", &head)), "two claims verdicts"),
        (twice, "more than one claims verdict table"),
        (written, "only gal writes"),
    ] {
        let error = claims.review_claims_payload(&receipt).unwrap_err();
        assert!(error.contains(expected), "{expected}: {error}");
    }
    assert!(repo.unified_review_rounds().is_empty());
}

#[test]
fn unified_review_a_merge_step_keeps_the_comparison_start_at_the_reviewed_head() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (repo, first) = unified_review_repo();
    let claims = repo.unified_review_load("", &first).unwrap();
    let placed = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[
                ("C1", "PASS", &first),
                ("C2", "PASS", &first),
                ("C3", "PASS", &first),
            ],
            "",
        ),
    );
    // The integration branch brings in a change of the file that C2 cites.
    repo.unified_review_write("crates/core/src/pipe.rs", "// merged\n");
    let merged = repo.unified_review_commit();
    let (root, prompt) = (repo.unified_review_root(), repo.unified_review_prompt());
    let planned =
        super::super::finalize_scope::merge_tests(root, &prompt, "", &first, &first, &merged)
            .unwrap();
    let rows = super::super::finalize_scope::run_planned_tests(root, &prompt, planned);
    assert!(
        rows.iter().all(|row| row.state == CheckState::Pass),
        "{rows:?}"
    );
    let rounds = repo.unified_review_rounds();
    assert_eq!(rounds.len(), 1, "{rounds:?}");
    assert_eq!(rounds[0]["head"], merged.as_str());
    assert_eq!(rounds[0]["review"]["head"], first.as_str());
    assert_eq!(
        unified_review_needing(repo.unified_review_load(&placed, &merged)),
        ["C2"]
    );
    // A record without a reviewed HEAD compares every row.
    let ledger = super::super::finalize_scope::rounds_ledger_resolve(root, &prompt, None)
        .unwrap()
        .path;
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
    value["rounds"][0]["review"]
        .as_object_mut()
        .unwrap()
        .remove("head");
    std::fs::write(&ledger, value.to_string()).unwrap();
    assert_eq!(
        unified_review_needing(repo.unified_review_load(&placed, &merged)),
        ["C1", "C2", "C3"]
    );
}

#[test]
fn review_claims_load_starts_at_the_own_member_review() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (repo, first) = unified_review_repo();
    // A feature branch with two plans, which share one ledger.
    repo.unified_review_git(&["branch", "-m", "main"]);
    repo.unified_review_git(&["checkout", "-q", "-b", "feature"]);
    let prompt = format!(
        "## Tasks\n\n- [x] {} \u{2014} done. *({first})*\n\n## Review Results\n",
        tid(1)
    );
    repo.unified_review_write(UNIFIED_REVIEW_PROMPT, &prompt);
    repo.unified_review_write(".dev/plans/other.prompt.md", &prompt);
    let head = repo.unified_review_commit();
    let claims = repo.unified_review_load("", &head).unwrap();
    let plans = vec!["other".to_owned(), "review".to_owned()];
    assert_eq!(claims.plans.as_deref(), Some(plans.as_slice()));
    let placed = repo.unified_review_place(
        &claims,
        &unified_review_receipt(
            &[
                ("C1", "PASS", &head),
                ("C2", "PASS", &head),
                ("C3", "PASS", &head),
            ],
            "",
        ),
    );
    // The other plan is reviewed at a later commit, which changes the file that C2 cites.
    repo.unified_review_write("crates/core/src/pipe.rs", "// changed\n");
    let second = repo.unified_review_commit();
    super::super::finalize_scope::record_round_review(
        &claims.ledger,
        Some(&plans),
        "other",
        &second,
        "PASS",
        &[],
        || Ok(true),
    )
    .unwrap();
    let rounds = repo.unified_review_rounds();
    assert_eq!(rounds[0]["reviews"]["review"]["head"], head.as_str());
    assert_eq!(rounds[1]["reviews"]["other"]["head"], second.as_str());
    assert!(rounds[0].get("review").is_none(), "{rounds:?}");
    // The comparison starts at the own review, so the change since then is found.
    assert_eq!(
        unified_review_needing(repo.unified_review_load(&placed, &second)),
        ["C2"]
    );
}

#[test]
fn unified_review_a_full_ledger_refuses_the_review_before_placement() {
    let (repo, head) = unified_review_repo();
    let claims = repo.unified_review_load("", &head).unwrap();
    for round in ["one", "two", "three"] {
        super::super::finalize_scope::record_round_review(
            &claims.ledger,
            None,
            "plan",
            round,
            "PASS",
            &[],
            || Ok(true),
        )
        .unwrap();
    }
    let receipt = unified_review_receipt(
        &[
            ("C1", "PASS", &head),
            ("C2", "PASS", &head),
            ("C3", "PASS", &head),
        ],
        "",
    );
    let error = claims.review_claims_payload(&receipt).unwrap_err();
    assert!(error.contains("cannot open another one"), "{error}");
}

#[test]
fn unified_review_the_shape_check_needs_every_claims_row() {
    let tmp = TempDir::new().unwrap();
    write_resolvable_fn(&tmp, "probe_one_behavior");
    let table = "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n\
             | C1 | README.md:1-1 | One. | a.rs | rationale: r |\n\
             | C2 | README.md:2-2 | Two. | b.rs | rationale: r |\n";
    let header =
        "| ID | Claim | Code | Proof | Verdict | Commit |\n| --- | --- | --- | --- | --- | --- |\n";
    let one = "| C1 | One. | a.rs | rationale: r | PASS | abc |\n";
    let two = "| C2 | Two. | b.rs | rationale: r | FAIL | abc |\n";
    let empty = "| C2 | Two. | b.rs | rationale: r |  |  |\n";
    std::fs::create_dir_all(tmp.path().join(".dev/plans")).unwrap();
    std::fs::write(tmp.path().join(".dev/plans/demo.claims.md"), table).unwrap();
    for rows in [
        String::new(),
        format!("{header}{one}"),
        format!("{header}{one}{empty}"),
    ] {
        let body = format!("{VALID_REVIEW_BODY}\n{rows}");
        let prompt = write_prompt_with_review(&tmp, &body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Fail, "{rows}");
        assert!(out.summary.contains("no verdict for"), "{}", out.summary);
    }
    let body = format!("{VALID_REVIEW_BODY}\n{header}{one}{two}");
    let prompt = write_prompt_with_review(&tmp, &body);
    let out = check_finalize_review_shape(&prompt, tmp.path());
    assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
}

#[test]
fn finalize_gate_progress_step_lines_name_the_step_and_its_duration() {
    assert_eq!(
        finalize_gate_progress_start_line("tests"),
        "FINALIZE_PROGRESS: step=tests start"
    );
    assert_eq!(
        finalize_gate_progress_end_line("tests", Duration::from_millis(1500)),
        "FINALIZE_PROGRESS: step=tests elapsed_ms=1500"
    );
}

#[test]
fn finalize_gate_progress_step_returns_the_value_of_its_work() {
    assert_eq!(finalize_gate_progress_step("unit", || 7), 7);
}

#[test]
fn finalize_gate_progress_engine_line_turns_the_counts_into_a_fraction() {
    assert_eq!(
        finalize_gate_progress_engine_line("TEST_RUN_PROGRESS: done=3 total=12").as_deref(),
        Some("FINALIZE_PROGRESS: tests 3/12")
    );
}

#[test]
fn finalize_gate_progress_engine_line_names_the_failed_unit_and_its_kind() {
    assert_eq!(
        finalize_gate_progress_engine_line("TEST_RUN_UNIT_FAIL: unit-004 timeout").as_deref(),
        Some("FINALIZE_UNIT_FAIL: unit-004 timeout")
    );
}

#[test]
fn finalize_gate_progress_engine_line_ignores_every_other_line() {
    for line in [
        "TEST_RUN_HEARTBEAT: units 30",
        "TEST_RUN_PROGRESS: done=3",
        "TEST_RUN_PROGRESS: total=3 done=1",
        "FINALIZE_UNIT_FAIL: unit-004 timeout",
        "",
    ] {
        assert_eq!(finalize_gate_progress_engine_line(line), None, "{line}");
    }
}

#[test]
fn finalize_gate_receipt_started_row_blocks_and_names_the_process() {
    let row = finalize_gate_receipt_started_row("2026-12-09T10:00:00Z", 4242);
    assert_eq!(row.name, "gate-run");
    assert_eq!(row.state, CheckState::NotRun);
    assert!(
        row.summary.starts_with(
            "BLOCKER finalize-gate-interrupted: the gate started at 2026-12-09T10:00:00Z as process 4242 "
        ),
        "{}",
        row.summary
    );
    let receipt = Receipt { checks: vec![row] };
    assert!(!receipt.passed());
    assert!(render_finalize_receipt(&receipt, HygieneMode::Full).contains("overall: fail"));
}

#[test]
fn finalize_gate_receipt_started_write_replaces_an_earlier_receipt() {
    let tmp = tempfile::tempdir().unwrap();
    let receipt = tmp.path().join("nested").join("finalize.receipt.md");
    finalize_gate_receipt_started_write(&receipt, "overall: pass").unwrap();
    finalize_gate_receipt_started_write(&receipt, "overall: fail").unwrap();
    assert_eq!(std::fs::read_to_string(&receipt).unwrap(), "overall: fail");
}

#[test]
fn finalize_gate_receipt_started_withdraw_keeps_a_receipt_outside_a_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let receipt = tmp.path().join("finalize.receipt.md");
    std::fs::write(&receipt, "overall: fail").unwrap();
    finalize_gate_receipt_started_withdraw(tmp.path(), &receipt);
    assert!(receipt.exists());
}
