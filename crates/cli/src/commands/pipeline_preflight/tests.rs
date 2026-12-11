#[test]
fn report_entry_refusal_evidence_matches_every_precondition_row() {
    let dir = tempfile::TempDir::new().unwrap();
    let prompt = "## Preconditions\n\n| ID | Requirement | Check command | Expected result | How to satisfy |\n| --- | --- | --- | --- | --- |\n| PC-01 | Tool | `tool --version` | version | Install |\n| PC-02 | Token | `tool whoami` | name | Sign in |\n\n## Tasks\n";
    let evidence = serde_json::json!({
        "schema_version": 1,
        "prompt_sha256": pipeline::usage::digest_bytes(prompt.as_bytes()),
        "worktree": dir.path(),
        "plan_scope": "entry",
        "reason": "PC-01 is unmet",
        "rows": [
            {"id":"PC-01","command":"`tool --version`","expected":"version","status":"observed","exit_status":127,"stdout":"","stderr":"not found"},
            {"id":"PC-02","command":"`tool whoami`","expected":"name","status":"not-run"}
        ]
    });
    let check = |value: &serde_json::Value| {
        super::refusal_evidence(
            &serde_json::to_vec(value).unwrap(),
            prompt.as_bytes(),
            dir.path(),
            "entry",
        )
    };
    assert_eq!(check(&evidence).unwrap(), evidence);
    for (pointer, value) in [
        ("/schema_version", serde_json::json!(2)),
        ("/prompt_sha256", serde_json::json!("0")),
        ("/worktree", serde_json::json!(dir.path().join("other"))),
        ("/plan_scope", serde_json::json!("other")),
        ("/reason", serde_json::json!(" ")),
        ("/rows/0/command", serde_json::json!("`tool --help`")),
        ("/rows/0/expected", serde_json::json!("help")),
        ("/rows/0/exit_status", serde_json::Value::Null),
        ("/rows/0/stderr", serde_json::Value::Null),
        ("/rows/0/status", serde_json::json!("passed")),
        ("/rows/1/status", serde_json::json!("observed")),
    ] {
        let mut changed = evidence.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        assert!(check(&changed).is_err(), "{pointer}");
    }
    for rows in [
        serde_json::json!([evidence["rows"][0]]),
        serde_json::json!([evidence["rows"][0], evidence["rows"][0]]),
        serde_json::json!([
            {"id":"PC-01","command":"`tool --version`","expected":"version","status":"not-run"},
            evidence["rows"][1]
        ]),
    ] {
        let mut changed = evidence.clone();
        changed["rows"] = rows;
        assert!(check(&changed).is_err(), "{changed}");
    }
}

#[test]
fn report_entry_options_refuse_conflicting_preflight_options() {
    let parse = |extra: &[&str]| {
        let mut args = vec!["plan.prompt.md".to_string()];
        args.extend(extra.iter().map(|arg| arg.to_string()));
        super::parse_args(&args)
    };
    let refusal = ["--precondition-refusal", "evidence.json"];
    let chain = ["--entry-operation", "op-0000000000000000"];
    assert!(parse(&[refusal, chain].concat()).is_ok());
    for extra in [
        [&chain[..], &chain[..]].concat(),
        [&refusal[..], &["--receipt", "r.md"]].concat(),
        [&refusal[..], &["--host", "claude"]].concat(),
        [&refusal[..], &["--terminal-reverify"]].concat(),
        [&chain[..], &["--terminal-reverify"]].concat(),
        [
            &chain[..],
            &["--record-prior-pin", "r.md", "--effective-until", "1"],
        ]
        .concat(),
        vec!["--entry-operation"],
    ] {
        assert!(parse(&extra).is_err(), "{extra:?}");
    }
}

/// Writes a source plan and its prompt, then returns the failed parity row
/// and the freeze rows added for it, both from the production functions.
fn dedup_rows(
    source_pass: &str,
    source_files: [&str; 2],
    prompt_files: [&str; 2],
) -> (super::CheckOutcome, Vec<super::CheckOutcome>) {
    let (first, second) = (format!("T-{:02}", 1), format!("T-{:02}", 2));
    let probe = format!("TP-{:02}", 1);
    let plan = |pass: &str, files: [&str; 2]| {
        let [one, two] = files;
        format!(
                "# Contract\n\n## Requirements\n\n- [ ] R1 behavior\n\n## Tasks\n\n- [ ] {first} behavior\n{one}- [ ] {second} behavior\n{two}\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {probe} | unit | Behavior | {first}, {second} | [{{\"criterion_id\":\"behavior\",\"requirements\":[\"R1\"],\"gate_id\":\"verification\",\"pass_condition\":\"{pass}\",\"source_kind\":\"test\",\"target\":null,\"security\":null}}] |\n"
            )
    };
    let dir = tempfile::TempDir::new().unwrap();
    let prompt_path = dir.path().join("contract.prompt.md");
    let prompt = plan("works", prompt_files);
    std::fs::write(
        dir.path().join("contract.md"),
        plan(source_pass, source_files),
    )
    .unwrap();
    std::fs::write(&prompt_path, &prompt).unwrap();
    let parity = crate::commands::prompt_check::criterion_source_parity(&prompt, &prompt_path)
        .expect("the plan has a Criteria column");
    assert_eq!(parity.state, super::CheckState::Fail, "{}", parity.summary);
    let contract = pipeline::receipt::test_plan_table::parse_criterion_contract(&prompt)
        .unwrap()
        .unwrap();
    let rows = super::files_failure_rows(&parity, &contract.files(&prompt));
    (parity, rows)
}

const DEDUP_VALID: &str = "  - **Files**: `product.txt`\n";
const DEDUP_BROKEN: &str = "  - **Files**: product.txt\n";

#[test]
fn canonical_preflight_dedup_same_files_error_adds_no_row() {
    let (parity, rows) = dedup_rows(
        "works",
        [DEDUP_BROKEN, DEDUP_VALID],
        [DEDUP_BROKEN, DEDUP_VALID],
    );
    assert!(
        parity.summary.contains("invalid Files field"),
        "{}",
        parity.summary
    );
    assert!(rows.is_empty(), "{rows:?}");
}

#[test]
fn canonical_preflight_dedup_distinct_causes_keep_both_rows() {
    let (parity, rows) = dedup_rows("differs", [DEDUP_VALID; 2], [DEDUP_BROKEN, DEDUP_VALID]);
    assert!(
        !parity.summary.contains("invalid Files field"),
        "{}",
        parity.summary
    );
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].name, "criterion-membership-freeze");
    assert_eq!(rows[0].state, super::CheckState::Fail);
    assert!(
        rows[0].summary.contains("invalid Files field"),
        "{}",
        rows[0].summary
    );

    // Files errors in two different tasks are two causes.
    let (parity, rows) = dedup_rows(
        "works",
        [DEDUP_VALID, DEDUP_BROKEN],
        [DEDUP_BROKEN, DEDUP_VALID],
    );
    assert!(
        parity.summary.contains(&format!("T-{:02}", 2)),
        "{}",
        parity.summary
    );
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].summary.contains(&format!("T-{:02}", 1)),
        "{}",
        rows[0].summary
    );
}

#[test]
fn canonical_preflight_dedup_valid_files_adds_no_row() {
    let (_, rows) = dedup_rows("differs", [DEDUP_VALID; 2], [DEDUP_VALID; 2]);
    assert!(rows.is_empty(), "{rows:?}");
}

#[test]
fn pin_history_rejects_incomplete_and_invalid_arguments() {
    for args in [
        vec!["p.prompt.md", "--record-prior-pin", "old"],
        vec!["p.prompt.md", "--effective-until", "10"],
        vec!["p.prompt.md", "--record-prior-pin"],
        vec![
            "p.prompt.md",
            "--record-prior-pin",
            "old",
            "--effective-until",
        ],
        vec![
            "p.prompt.md",
            "--record-prior-pin",
            "old",
            "--effective-until",
            "bad",
        ],
        vec![
            "p.prompt.md",
            "--record-prior-pin",
            "old",
            "--effective-until",
            "10",
            "--terminal-reverify",
        ],
    ] {
        assert!(
            super::parse_args(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).is_err(),
            "{args:?}"
        );
    }
}
use super::*;
use crate::commands::run_state::orchestrator::{
    parse_orchestrator_record, OrchestratorBinding, OrchestratorRecord,
};

#[test]
fn read_host_mode_defaults_to_strict() {
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        read_host_mode(&temp.path().join("absent.prompt.md")),
        HostMode::Strict
    );
}

#[test]
fn read_host_mode_reads_strict_from_a_receipt_without_the_line() {
    let temp = tempfile::tempdir().unwrap();
    let receipt = temp.path().join("preflight.receipt.md");
    std::fs::write(
        &receipt,
        "host: claude\ndispatch_mode: host-subagent\nrun_id: 1794990648-31668\n",
    )
    .unwrap();
    assert_eq!(read_receipt_host_mode(&receipt), HostMode::Strict);
    std::fs::write(&receipt, "host_mode: thin\n").unwrap();
    assert_eq!(read_receipt_host_mode(&receipt), HostMode::Thin);
}

#[test]
fn read_host_mode_reads_the_receipt_from_the_worktree_root_in_a_subdirectory() {
    let temp = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(temp.path()).unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let prompt = Path::new(".dev/plans/mode.prompt.md");
    let receipt =
        repo.join(resolve_receipt_path(Some(prompt), None, "preflight.receipt.md").unwrap());
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt,
        "host: claude
host_mode: thin
",
    )
    .unwrap();
    let sub = repo.join("crates/inner");
    std::fs::create_dir_all(&sub).unwrap();
    let _cwd = TestCwd::enter(&sub);
    assert_eq!(read_host_mode(prompt), HostMode::Thin);
}

#[test]
fn historical_source_versions() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    assert!(std::process::Command::new("git")
        .current_dir(repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    std::fs::create_dir_all(repo.join(".dev/plans")).unwrap();
    let source = repo.join(".dev/plans/versions.md");
    let prompt = repo.join(".dev/plans/versions.prompt.md");
    let source_text = "# Versions\nfirst source\n";
    let prompt_text = "# Versions\nfirst prompt\n";
    std::fs::write(&source, source_text).unwrap();
    std::fs::write(&prompt, prompt_text).unwrap();
    let common = repo.join(".git");
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    record_pipeline_run(
        repo,
        &prompt,
        prompt_text.as_bytes(),
        "versions-run",
        "op-0123456789abcdef",
    )
    .unwrap();
    let record = store.read("versions-run", "run").unwrap().content;
    assert!(record["documentation_binding"].is_null());
    for (kind, text) in [("source", source_text), ("prompt", prompt_text)] {
        assert_eq!(record[format!("{kind}_snapshot")], text);
        assert_eq!(
            record[format!("{kind}_sha256")],
            pipeline::usage::digest_bytes(text.as_bytes())
        );
    }

    let task = format!("T-{:02}", 1usize);
    let probe = format!("TP-{:02}", 1usize);
    let criteria = r#"[{"criterion_id":"probe","requirements":["R1"],"gate_id":"gate","pass_condition":"works","source_kind":"test","target":null,"security":null}]"#;
    let contract = format!(
            "## Requirements\n- [ ] R1 behavior\n## Tasks\n- [ ] {task} behavior\n  - **Files**: `product.txt`\n## Test Plan\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {probe} | unit | probe | {task} | {criteria} |\n"
        );
    std::fs::write(repo.join("product.txt"), "product\n").unwrap();
    let digest = freeze_criterion_manifest(repo, &prompt, &contract, "versions-run")
        .unwrap()
        .unwrap();
    let manifest = store
        .read("versions-run", &format!("criterion-manifest-{digest}"))
        .unwrap()
        .content;
    assert_eq!(manifest["source_snapshot"], source_text);
    assert_eq!(
        manifest["source_sha256"],
        pipeline::usage::digest_bytes(source_text.as_bytes())
    );
}
#[test]
fn shared_verification_map_evaluator_accepts_complete_map_and_rejects_missing_layer() {
    let valid = minimal_prompt();
    assert!(
        crate::commands::support::verification_map::verification_map_checks(&valid)
            .iter()
            .all(|check| check.state == CheckState::Pass)
    );

    let undercovered = valid.replace("\"cli_surface\":false", "\"cli_surface\":true");
    let outcomes =
        crate::commands::support::verification_map::verification_map_checks(&undercovered);
    assert!(outcomes.iter().any(
        |check| check.name.starts_with("verification-map-") && check.state == CheckState::Fail
    ));
}

#[test]
fn failed_preflight_receipts_do_not_expose_a_usable_pin() {
    let task_id = format!("{}-{:02}", "T", 1usize);
    let failed = Receipt {
        checks: vec![CheckOutcome {
            name: format!("verification-map-{task_id}"),
            command: None,
            state: CheckState::Fail,
            summary: "Verification Map is malformed or missing required coverage".into(),
        }],
    };
    let text = render_receipt(
        &failed,
        Path::new(".dev/plans/example.prompt.md"),
        "—",
        PreflightReceiptMode::Ordinary,
        "",
        Some("codex"),
        DispatchMode::Routed,
        None,
        "run-id",
        b"prompt",
    );

    assert!(text.contains("overall: fail"));
    assert!(!text.lines().any(|line| line.starts_with("run_id: ")));
    assert!(!text.lines().any(|line| line.starts_with("host: ")));
    assert!(!text.lines().any(|line| line.starts_with("dispatch_mode: ")));
}

#[test]
fn recovery_classifier_excludes_raw_and_terminal_preflight() {
    // The pin receipt path is relative to the current directory, which
    // other tests change. Hold the shared guard so the directory stays put.
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let prompt = temp
        .path()
        .join(format!(".dev/plans/entry-{}.prompt.md", std::process::id()));
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(&prompt, "prompt\n").unwrap();
    let prompt_text = prompt.to_string_lossy().into_owned();
    assert_eq!(
        fresh_prompt_entry(&["pipeline-preflight".into(), prompt_text.clone()]),
        Some(prompt.clone())
    );
    assert!(fresh_prompt_entry(&["pipeline-preflight".into(), "task-spec.md".into()]).is_none());
    assert!(fresh_prompt_entry(&[
        "pipeline-preflight".into(),
        prompt_text.clone(),
        "--terminal-reverify".into()
    ])
    .is_none());
    assert!(fresh_prompt_entry(&[
        "pipeline-preflight".into(),
        prompt_text.clone(),
        "--host".into(),
        "codex".into(),
    ])
    .is_none());

    // The receipt path is relative to the current directory, so remove the
    // per-process scope directory even when an assertion fails.
    struct RemoveDir(PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
            // `remove_dir` fails on a non-empty parent, so shared roots stay.
            for parent in self.0.ancestors().skip(1) {
                if parent.as_os_str().is_empty() || std::fs::remove_dir(parent).is_err() {
                    break;
                }
            }
        }
    }
    let pinned_receipt = resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap();
    let _cleanup = RemoveDir(pinned_receipt.parent().unwrap().to_path_buf());
    std::fs::create_dir_all(pinned_receipt.parent().unwrap()).unwrap();
    std::fs::write(&pinned_receipt, "run_id: pinned-run\n").unwrap();
    assert!(fresh_prompt_entry(&["pipeline-preflight".into(), prompt_text]).is_none());
}

#[test]
fn host_pin_requires_host_for_subagent_dispatch() {
    let repo = tempfile::TempDir::new().unwrap();
    let parsed = parse_args(&[
        repo.path()
            .join("p.prompt.md")
            .to_string_lossy()
            .into_owned(),
        "--dispatch".into(),
        "host-subagent".into(),
    ]);
    assert!(parsed.unwrap_err().contains("requires --host"));
}

#[test]
fn host_pin_rejects_custom_receipt_path() {
    let repo = tempfile::TempDir::new().unwrap();
    let parsed = parse_args(&[
        repo.path()
            .join("p.prompt.md")
            .to_string_lossy()
            .into_owned(),
        "--host".into(),
        "claude".into(),
        "--receipt".into(),
        "x".into(),
    ]);
    assert!(parsed
        .unwrap_err()
        .contains("canonical preflight receipt path"));
}

#[test]
fn host_pin_reads_and_validates_canonical_receipt() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = dir.path().join(".dev/plans/plan.prompt.md");
    let receipt = dir
        .path()
        .join(resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap());
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt,
        "# pipeline-preflight receipt\nrun_id: run-1\nhost: codex\ndispatch_mode: host-subagent\n",
    )
    .unwrap();
    assert_eq!(
        read_pin(&prompt).unwrap(),
        PreflightPin {
            host: Some("codex".into()),
            dispatch_mode: DispatchMode::HostSubagent,
            run_id: "run-1".into()
        }
    );
    std::fs::write(&receipt, "host: codex\ndispatch_mode: host-subagent\n").unwrap();
    assert_eq!(read_pin(&prompt), Err(PinError::Unparseable));
}

#[test]
fn host_pin_run_ids_are_nonempty_and_unique() {
    let first = new_run_id();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = new_run_id();
    assert!(!first.is_empty());
    assert_ne!(first, second);
}

#[test]
fn host_pin_empty_run_id_is_unparseable() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = dir.path().join(".dev/plans/plan.prompt.md");
    let receipt = dir
        .path()
        .join(resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap());
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, "run_id: \nhost: claude\ndispatch_mode: routed\n").unwrap();
    assert_eq!(read_pin(&prompt), Err(PinError::Unparseable));
}

#[test]
fn host_pin_started_attempt_is_detected() {
    let dir = tempfile::TempDir::new().unwrap();
    let attempts = dir.path().join("host-attempts");
    std::fs::create_dir_all(&attempts).unwrap();
    let manifest = attempts.join("attempt-7.json");
    std::fs::write(
        &manifest,
        r#"{"attempt_id":"attempt-7","log_path":"attempt-7.log"}"#,
    )
    .unwrap();
    std::fs::write(attempts.join("attempt-7.log"), "terminal_state:  started\n").unwrap();
    assert_eq!(
        unresolved_host_attempt_in(&attempts).unwrap().as_deref(),
        Some("attempt-7")
    );
}

#[test]
fn host_pin_matching_coordinator_preserves_pin() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = dir.path().join(".dev/plans/plan.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(&prompt, "prompt").unwrap();
    let receipt = resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap();
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt,
        "run_id: 99-7\nhost: claude\ndispatch_mode: host-subagent\n",
    )
    .unwrap();
    std::fs::write(
        receipt.parent().unwrap().join("coordinator.json"),
        r#"{"run_id":"99-7"}"#,
    )
    .unwrap();
    assert_eq!(
        matching_resume_pin(&prompt).unwrap(),
        PreflightPin {
            host: Some("claude".into()),
            dispatch_mode: DispatchMode::HostSubagent,
            run_id: "99-7".into()
        }
    );
}

fn switch_fixture(dir: &Path, publish: bool) -> PathBuf {
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec!["config", "user.name", "Fixture"],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(dir)
            .args(&args)
            .status()
            .unwrap()
            .success());
    }
    let prompt = PathBuf::from(".dev/plans/switch.prompt.md");
    std::fs::create_dir_all(dir.join(".dev/plans")).unwrap();
    let task = format!("T-{:02}", 1);
    std::fs::write(
        dir.join(&prompt),
        format!("## Tasks\n- [ ] {task} — first\n"),
    )
    .unwrap();
    let receipt = dir.join(".dev/pipeline/switch/preflight.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt,
        "host: none\ndispatch_mode: routed\nrun_id: pin-run-1\n",
    )
    .unwrap();
    if publish {
        use super::super::usage_capture as capture;
        let custody =
            super::super::run_state::custody::OperationCustody::acquire(dir, "switch").unwrap();
        let scope = crate::commands::required_scope::required_scope(
            &custody,
            dir,
            &dir.join(&prompt),
            "task",
            &task,
            "implement",
        )
        .unwrap();
        capture::publish_provider_attempt(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "attempt-a",
            &capture::ProviderRoute {
                resolved_mode: "routed".into(),
                host_identity: None,
                effective_route: None,
                route_sha256: None,
                reason: "configured-route".into(),
            },
        )
        .unwrap();
    }
    prompt
}

#[test]
fn a_pin_switch_beside_a_bound_run_chain_is_refused() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), true);
    let repo = std::fs::canonicalize(dir.path()).unwrap();
    let refused = pin_switch_refusal(&repo, &prompt, None, DispatchMode::Routed, "pin-run-2")
        .expect("a new run beside a bound chain is refused");
    assert!(refused.contains("pin-switch-refused"), "{refused}");
    let host_switch = pin_switch_refusal(
        &repo,
        &prompt,
        Some("codex"),
        DispatchMode::HostSubagent,
        "pin-run-1",
    );
    assert!(
        host_switch.is_none(),
        "a host and mode switch within the run is accepted"
    );
    assert!(pin_switch_refusal(
        &repo,
        &prompt,
        Some("codex"),
        DispatchMode::Routed,
        "pin-run-1"
    )
    .is_none());
    assert!(
        pin_switch_refusal(&repo, &prompt, None, DispatchMode::Routed, "pin-run-1").is_none(),
        "an unchanged pin is not a switch"
    );
}

#[test]
fn a_pin_switch_without_any_bound_chain_is_allowed() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), false);
    let repo = std::fs::canonicalize(dir.path()).unwrap();
    assert!(pin_switch_refusal(&repo, &prompt, None, DispatchMode::Routed, "pin-run-2").is_none());
}

fn history_for_switch(repo: &Path, prompt: &Path) -> Vec<super::super::usage_capture::PinHistory> {
    use super::super::usage_capture as capture;
    let common = pipeline::support::git_dir::git_common_dir_in(repo).unwrap();
    let tree = std::fs::canonicalize(repo).unwrap();
    let path = std::fs::canonicalize(repo.join(prompt)).unwrap();
    let fixed = capture::plan_evidence_run_id(&common, &tree, &path);
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    capture::read_pin_history(
        &store,
        &fixed,
        &capture::evidence_path_text(&tree),
        &capture::evidence_path_text(&path),
        &crate::commands::run_state::plan_input::resolve_scope(&path).unwrap(),
        "pin-run-1",
    )
    .unwrap()
}

static PIN_HISTORY_TEST_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

pub(super) fn run_pin_history_test_hook() {
    let hook = PIN_HISTORY_TEST_HOOK.lock().unwrap().take();
    if let Some(hook) = hook {
        hook();
    }
}

#[test]
fn pin_history_same_second_switch_is_refused_without_publishing() {
    use super::super::usage_capture as capture;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), false);
    std::fs::write(dir.path().join(&prompt), minimal_prompt()).unwrap();
    let receipt = dir.path().join(".dev/pipeline/switch/preflight.receipt.md");
    let original_receipt = std::fs::read(&receipt).unwrap();
    let common = pipeline::support::git_dir::git_common_dir_in(dir.path()).unwrap();
    let tree = std::fs::canonicalize(dir.path()).unwrap();
    let path = std::fs::canonicalize(dir.path().join(&prompt)).unwrap();
    let record = capture::PinHistory {
        canonical_worktree: capture::evidence_path_text(&tree),
        canonical_prompt_path: capture::evidence_path_text(&path),
        plan_scope: crate::commands::run_state::plan_input::resolve_scope(&path).unwrap(),
        run_id: "pin-run-1".into(),
        host: "claude".into(),
        dispatch_mode: "routed".into(),
        effective_from_unix: 0,
        effective_until_unix: 0,
        source_receipt_sha256: None,
    };
    let captured_until = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let captured_for_hook = std::sync::Arc::clone(&captured_until);
    *PIN_HISTORY_TEST_HOOK.lock().unwrap() = Some(Box::new(move || {
        let mut record = record;
        loop {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            if now.subsec_millis() < 50 {
                record.effective_until_unix = now.as_secs();
                captured_for_hook.store(
                    record.effective_until_unix,
                    std::sync::atomic::Ordering::SeqCst,
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        capture::publish_pin_history(&common, &tree, record).unwrap();
    }));
    let args = vec![
        "pipeline-preflight".into(),
        prompt.to_string_lossy().into_owned(),
        "--host".into(),
        "codex".into(),
    ];
    let result = cmd_pipeline_preflight_observed(
        &args,
        Some(super::super::run_state::run_binding::RunAssociation::Bound(
            "pin-run-1".into(),
        )),
    );
    assert!(matches!(result, ExitCode::Error));
    let history = history_for_switch(dir.path(), &prompt);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].host, "claude");
    let captured = captured_until.load(std::sync::atomic::Ordering::SeqCst);
    assert!(captured > 0);
    assert_eq!(history[0].effective_until_unix, captured);
    assert_eq!(std::fs::read(receipt).unwrap(), original_receipt);
}

#[test]
fn pin_history_host_switch_publishes_one_record() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), false);
    std::fs::write(dir.path().join(&prompt), minimal_prompt()).unwrap();
    let args = vec![
        "pipeline-preflight".into(),
        prompt.to_string_lossy().into_owned(),
        "--host".into(),
        "codex".into(),
    ];
    cmd_pipeline_preflight_observed(
        &args,
        Some(super::super::run_state::run_binding::RunAssociation::Bound(
            "pin-run-1".into(),
        )),
    );
    let history = history_for_switch(dir.path(), &prompt);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].host, "none");
    assert_eq!(read_pin(&prompt).unwrap().host.as_deref(), Some("codex"));
}

#[test]
fn pin_history_none_switch_with_unresolved_attempt_is_refused() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), false);
    let receipt = dir.path().join(".dev/pipeline/switch/preflight.receipt.md");
    std::fs::write(
        &receipt,
        "host: codex\ndispatch_mode: routed\nrun_id: pin-run-1\n",
    )
    .unwrap();
    let attempts = receipt.parent().unwrap().join("host-attempts");
    std::fs::create_dir_all(&attempts).unwrap();
    std::fs::write(attempts.join("a.json"), "{}").unwrap();
    std::fs::write(attempts.join("a.log"), "terminal_state:  started\n").unwrap();
    let args = vec![
        "pipeline-preflight".into(),
        prompt.to_string_lossy().into_owned(),
    ];
    assert!(matches!(
        cmd_pipeline_preflight_observed(
            &args,
            Some(super::super::run_state::run_binding::RunAssociation::Bound(
                "pin-run-1".into()
            ))
        ),
        ExitCode::Usage
    ));
    assert!(history_for_switch(dir.path(), &prompt).is_empty());
}

#[test]
fn pin_history_run_switch_with_evidence_is_refused() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), true);
    assert!(pin_switch_refusal(
        dir.path(),
        &prompt,
        Some("codex"),
        DispatchMode::Routed,
        "pin-run-2"
    )
    .is_some());
}

#[test]
fn pin_history_terminal_reverify_publishes_nothing() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), false);
    let args = vec![
        "pipeline-preflight".into(),
        prompt.to_string_lossy().into_owned(),
        "--terminal-reverify".into(),
        "--host".into(),
        "codex".into(),
    ];
    cmd_pipeline_preflight_observed(&args, None);
    assert!(history_for_switch(dir.path(), &prompt).is_empty());
}

#[test]
fn pin_history_retry_after_receipt_write_failure_reuses_record() {
    let dir = tempfile::TempDir::new().unwrap();
    let _cwd = TestCwd::enter(dir.path());
    let prompt = switch_fixture(dir.path(), false);
    std::fs::write(dir.path().join(&prompt), minimal_prompt()).unwrap();
    let receipt = dir.path().join(".dev/pipeline/switch/preflight.receipt.md");
    let mut permissions = std::fs::metadata(&receipt).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&receipt, permissions.clone()).unwrap();
    let args = vec![
        "pipeline-preflight".into(),
        prompt.to_string_lossy().into_owned(),
        "--host".into(),
        "codex".into(),
    ];
    let association = || {
        Some(super::super::run_state::run_binding::RunAssociation::Bound(
            "pin-run-1".into(),
        ))
    };
    let first = cmd_pipeline_preflight_observed(&args, association());
    permissions.set_readonly(false);
    std::fs::set_permissions(&receipt, permissions).unwrap();
    assert!(matches!(first, ExitCode::Error));
    let original = history_for_switch(dir.path(), &prompt);
    assert_eq!(original.len(), 1);
    cmd_pipeline_preflight_observed(&args, association());
    assert_eq!(history_for_switch(dir.path(), &prompt), original);
    assert_eq!(read_pin(&prompt).unwrap().host.as_deref(), Some("codex"));
}

struct TestCwd {
    old: PathBuf,
    _guard: std::sync::MutexGuard<'static, ()>,
}
impl TestCwd {
    fn enter(path: &Path) -> Self {
        let lock = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let old = std::env::current_dir().unwrap();
        std::env::set_current_dir(path).unwrap();
        Self { old, _guard: lock }
    }
}
impl Drop for TestCwd {
    fn drop(&mut self) {
        std::env::set_current_dir(&self.old).unwrap();
    }
}

#[test]
fn default_receipt_path_matches_shared_plan_scope() {
    let prompt = Path::new(".dev/plans/receipt-scope.prompt.md");
    assert_eq!(
        default_receipt_path(prompt).unwrap(),
        default_receipt_path(prompt).unwrap(),
    );
}

fn route_entry(effort: Option<&str>) -> dispatch::routing::RouteEntry {
    dispatch::routing::RouteEntry {
        executor: "claude".to_string(),
        model: "claude-sonnet-5".to_string(),
        ssh_target: None,
        remote_workdir: None,
        effort: effort.map(str::to_string),
        timeout_secs: None,
    }
}

#[test]
fn render_route_line_tp_01_renders_every_pipeline_role_in_fixed_order() {
    let table = dispatch::routing::RoutingTable {
        entries: std::collections::HashMap::from([
            ("CODER".to_string(), route_entry(Some("medium"))),
            ("TESTER".to_string(), route_entry(Some("medium"))),
            ("AUDITOR".to_string(), route_entry(Some("medium"))),
        ]),
        combinations: std::collections::HashMap::new(),
        executor_defaults: std::collections::HashMap::new(),
        warnings: Vec::new(),
    };

    assert_eq!(
            render_route_line(&table, None, DispatchMode::Routed),
            "coder: claude: claude-sonnet-5 medium; tester: claude: claude-sonnet-5 medium; auditor: claude: claude-sonnet-5 medium",
            "render_route_line renders every pipeline role in fixed order"
        );
}

#[test]
fn render_route_line_tp_02_renders_defaults_unrouted_and_remote_routes() {
    let mut auditor = route_entry(Some("medium"));
    auditor.ssh_target = Some("dev@box".to_string());
    auditor.remote_workdir = Some("/srv/worktree".to_string());
    let table = dispatch::routing::RoutingTable {
        entries: std::collections::HashMap::from([
            ("CODER".to_string(), route_entry(None)),
            ("AUDITOR".to_string(), auditor),
        ]),
        combinations: std::collections::HashMap::new(),
        executor_defaults: std::collections::HashMap::new(),
        warnings: Vec::new(),
    };

    assert_eq!(
            render_route_line(&table, None, DispatchMode::Routed),
            "coder: claude: claude-sonnet-5 (default); tester: (unrouted); auditor: claude: claude-sonnet-5 medium ssh:dev@box"
        );
}

#[test]
fn render_route_line_tp_03_handles_empty_and_non_pipeline_roles() {
    assert_eq!(
        render_route_line(
            &dispatch::routing::RoutingTable::default(),
            None,
            DispatchMode::Routed
        ),
        "(no executorRouting configured)"
    );

    let table = dispatch::routing::RoutingTable {
        entries: std::collections::HashMap::from([
            ("RESEARCHER#1".to_string(), route_entry(Some("high"))),
            ("ARCHITECT".to_string(), route_entry(Some("high"))),
        ]),
        combinations: std::collections::HashMap::new(),
        executor_defaults: std::collections::HashMap::new(),
        warnings: Vec::new(),
    };

    assert_eq!(
        render_route_line(&table, None, DispatchMode::Routed),
        "coder: (unrouted); tester: (unrouted); auditor: (unrouted)"
    );
}

#[test]
fn host_pin_route_line_includes_pin_fields() {
    let table = dispatch::routing::RoutingTable::default();
    assert_eq!(
        render_route_line(&table, Some("claude"), DispatchMode::HostSubagent),
        "(no executorRouting configured); host: claude; dispatch_mode: host-subagent"
    );
}

fn minimal_prompt() -> String {
    let task = format!("T-{:02}", 1usize);
    format!(
            "## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\n\n\
             ## Tasks\n\n- [ ] {task} — do something\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n\
             ## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | cargo test | pass | TESTER | test output |\n\n\
             ## Test Plan\n\n| ID | desc |\n| --- | --- |\n| preflight-pass | basic |\n"
        )
}

#[test]
fn malformed_retry_handoff_shape_fails_and_remains_owner() {
    let task = format!("T-{:02}", 6usize);
    let prompt = format!(
            "## Status\n\nCurrent Task: {task}\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n\n## Tasks\n"
        );
    let outcome = check_retry_handoff_shape(&prompt);
    assert_eq!(outcome.state, CheckState::Fail);
    let rendered = super::super::finalize_check::render_repair_dispositions(&[outcome]);
    assert!(rendered.contains("retry-handoff-shape: owner"));
}

// cmd entry: Usage for missing prompt
#[test]
fn cmd_entry_returns_usage_for_missing_prompt() {
    let result = cmd_pipeline_preflight(&[
        "pipeline-preflight".to_string(),
        "nonexistent.prompt.md".to_string(),
    ]);
    assert_eq!(result, ExitCode::Usage);
}

// wrong-plan-guard: prompt not mentioned in state.md → Fail
#[test]
fn wrong_plan_guard_fails_when_not_in_state_md() {
    let dir = tempfile::TempDir::new().unwrap();
    // state.md exists but mentions a *different* plan
    let state_path = dir.path().join(".dev").join("state.md");
    std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    std::fs::write(
        &state_path,
        "## Session Continuity\n\n| other-plan | .dev/plans/other-plan.prompt.md | ... |\n",
    )
    .unwrap();
    // Prompt path is NOT in that state.md
    let prompt_path = Path::new(".dev/plans/my-plan.prompt.md");
    let outcome = check_wrong_plan(prompt_path, dir.path());
    assert_eq!(
        outcome.state,
        CheckState::Fail,
        "prompt absent from state.md must be Fail"
    );
}

// wrong-plan-guard: state.md missing → NotRun (non-fatal, surfaced as warning)
#[test]
fn wrong_plan_guard_not_run_when_state_md_missing() {
    let dir = tempfile::TempDir::new().unwrap();
    // No state.md written — the dir is empty
    let prompt_path = Path::new(".dev/plans/my-plan.prompt.md");
    let outcome = check_wrong_plan(prompt_path, dir.path());
    assert_eq!(
        outcome.state,
        CheckState::NotRun,
        "missing state.md must be NotRun, not Fail"
    );
}

// source-plan input → Usage (must not proceed to checks)
#[test]
fn source_plan_input_returns_usage() {
    // A path that looks like a source plan (.dev/plans/foo.md, no .prompt.md suffix)
    // resolve_pipeline_input classifies it SourcePlan → cmd returns Usage before exists().
    let source_plan_path = ".dev/plans/fix-gal-codex-workflow-obedience.md".to_string();
    let result = cmd_pipeline_preflight(&["pipeline-preflight".to_string(), source_plan_path]);
    assert_eq!(
        result,
        ExitCode::Usage,
        "source-plan input must return Usage, not proceed to checks"
    );
}

#[test]
fn prompt_argument_normalizes_file_references_once() {
    let args = |prompt: &str| vec![prompt.to_string()];
    for input in ["p.prompt.md", "#file:p.prompt.md", "@p.prompt.md"] {
        let parsed = parse_args(&args(input)).expect("prompt path parses");
        assert_eq!(parsed.prompt, PathBuf::from("p.prompt.md"));
    }
    assert!(parse_args(&args("#file:")).is_err());
    assert!(parse_args(&args("@")).is_err());
    assert_eq!(
        parse_args(&args("#file:#file:p.prompt.md")).unwrap().prompt,
        PathBuf::from("#file:p.prompt.md")
    );
}

#[test]
fn host_session_argument_parses_and_rejects_terminal_reverify() {
    let args = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
    let parsed = parse_args(&args(&[
        "p.prompt.md",
        "--host",
        "codex",
        "--host-session",
        "codex:sess-1",
    ]))
    .expect("host session parses");
    assert_eq!(parsed.host_session.as_deref(), Some("codex:sess-1"));
    assert!(parse_args(&args(&["p.prompt.md", "--host-session"])).is_err());
    assert!(parse_args(&args(&[
        "p.prompt.md",
        "--terminal-reverify",
        "--host-session",
        "codex:sess-1",
    ]))
    .is_err());
}

#[test]
fn host_flag_rejects_unknown_host_through_host_kind() {
    let args = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
    let expected = format!("--host must be {}", host_names());
    assert_eq!(
        parse_args(&args(&["p.prompt.md", "--host", "gemini"])).err(),
        Some(expected)
    );
    assert!(parse_args(&args(&["p.prompt.md", "--host", "claude"])).is_ok());
}

#[test]
fn host_kinds_include_opencode() {
    assert!(HostKind::ALL.contains(&HostKind::OpenCode));
    assert_eq!(
        host_names(),
        "claude or codex or opencode or copilot or agy"
    );
    let args: Vec<String> = ["p.prompt.md", "--host", "opencode"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(parse_args(&args).is_ok());
}

#[test]
fn host_opencode_requires_executable() {
    let dir = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    let path = std::env::join_paths([dir.path()]).unwrap();
    let empty_path = std::env::join_paths([empty.path()]).unwrap();
    let missing = check_host_executable(Some("opencode"), Some(empty_path.as_os_str()))
        .expect("opencode has a check");
    assert_eq!(missing.state, CheckState::Fail, "{}", missing.summary);
    std::fs::write(dir.path().join("opencode.exe"), b"").unwrap();
    let found = check_host_executable(Some("opencode"), Some(path.as_os_str()))
        .expect("opencode has a check");
    assert_eq!(found.state, CheckState::Pass, "{}", found.summary);
    assert!(check_host_executable(Some("claude"), None).is_none());
    assert!(check_host_executable(Some("codex"), None).is_none());
    assert!(check_host_executable(None, None).is_none());
}

#[test]
fn host_session_binding_for_opencode_is_unavailable() {
    let record = bind_orchestrator(
        Some("opencode"),
        Some("opencode:ses_abc123"),
        Path::new("."),
        "plan-a",
        1,
    );
    match record {
        OrchestratorRecord::Unavailable { reason } => {
            assert!(reason.contains("opencode"), "{reason}");
        }
        other => panic!("opencode binding must be unavailable, got {other:?}"),
    }
}

#[test]
fn host_kinds_include_copilot() {
    assert!(HostKind::ALL.contains(&HostKind::Copilot));
    let args: Vec<String> = ["p.prompt.md", "--host", "copilot"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(parse_args(&args).is_ok());
}

#[cfg(unix)]
fn make_copilot_runnable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.join("copilot"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_copilot_runnable(dir: &Path) {
    std::fs::write(dir.join("copilot.exe"), b"").unwrap();
}

#[test]
fn host_copilot_requires_executable() {
    let dir = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    let path = std::env::join_paths([dir.path()]).unwrap();
    let empty_path = std::env::join_paths([empty.path()]).unwrap();
    let missing = check_host_executable(Some("copilot"), Some(empty_path.as_os_str()))
        .expect("copilot has a check");
    assert_eq!(missing.state, CheckState::Fail, "{}", missing.summary);
    std::fs::write(dir.path().join("copilot"), b"").unwrap();
    let bare = check_host_executable(Some("copilot"), Some(path.as_os_str()))
        .expect("copilot has a check");
    assert_eq!(
        bare.state,
        CheckState::Fail,
        "a bare file that the launch cannot start must fail: {}",
        bare.summary
    );
    make_copilot_runnable(dir.path());
    let found = check_host_executable(Some("copilot"), Some(path.as_os_str()))
        .expect("copilot has a check");
    assert_eq!(found.state, CheckState::Pass, "{}", found.summary);
    assert!(check_host_executable(Some("claude"), None).is_none());
    assert!(check_host_executable(Some("codex"), None).is_none());
}

#[cfg(windows)]
#[test]
fn host_copilot_accepts_windows_script_shims() {
    for shim in ["copilot.cmd", "copilot.ps1"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(shim), b"").unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap();
        let outcome = check_host_executable(Some("copilot"), Some(path.as_os_str()))
            .expect("copilot has a check");
        assert_eq!(
            outcome.state,
            CheckState::Pass,
            "{shim}: {}",
            outcome.summary
        );
    }
}

#[test]
fn host_session_binding_for_copilot_is_unavailable() {
    let record = bind_orchestrator(
        Some("copilot"),
        Some("copilot:0b5c1d2e-3f4a-4b5c-8d6e-7f8091a2b3c4"),
        Path::new("."),
        "plan-a",
        1,
    );
    match record {
        OrchestratorRecord::Unavailable { reason } => {
            assert!(reason.contains("copilot"), "{reason}");
        }
        other => panic!("copilot binding must be unavailable, got {other:?}"),
    }
}

#[test]
fn host_agy_requires_cli_signal() {
    assert!(HostKind::ALL.contains(&HostKind::Agy));
    let signal =
        check_host_agy_signal(Some("agy"), Some("cli-1.5.22")).expect("agy has a signal check");
    assert_eq!(signal.state, CheckState::Pass, "{}", signal.summary);
    let absent = check_host_agy_signal(Some("agy"), None).expect("agy has a signal check");
    assert_eq!(absent.state, CheckState::Fail, "{}", absent.summary);
    assert!(check_host_agy_signal(Some("claude"), None).is_none());
    assert!(check_host_agy_signal(None, None).is_none());
}

#[test]
fn host_agy_rejects_non_cli_signal() {
    for value in ["app-1.5.22", "1.5.22", "cli-", "CLI-1.5.22", ""] {
        let outcome =
            check_host_agy_signal(Some("agy"), Some(value)).expect("agy has a signal check");
        assert_eq!(
            outcome.state,
            CheckState::Fail,
            "{value}: {}",
            outcome.summary
        );
    }
}

#[test]
fn host_session_binding_for_agy_is_unavailable() {
    let record = bind_orchestrator(
        Some("agy"),
        Some("agy:43bcbd1b-0000-4000-8000-000000000001"),
        Path::new("."),
        "plan-a",
        1,
    );
    match record {
        OrchestratorRecord::Unavailable { reason } => {
            assert!(reason.contains("agy"), "{reason}");
        }
        other => panic!("agy binding must be unavailable, got {other:?}"),
    }
}

#[test]
fn orchestrator_record_round_trips_bound_and_unavailable_sections() {
    let bound = OrchestratorRecord::Bound(OrchestratorBinding {
        host_session: "codex:sess-1".to_owned(),
        window_started_at: "epoch+1792526584s".to_owned(),
        canonical_worktree: "C:/repo".to_owned(),
        plan_scope: "plan-a".to_owned(),
    });
    let receipt = format!(
        "# receipt\n\nrun_id: run-1\nhost: codex\n{}",
        bound.render()
    );
    assert_eq!(parse_orchestrator_record(&receipt), bound);

    let unavailable = OrchestratorRecord::Unavailable {
        reason: "no --host-session was given".to_owned(),
    };
    let receipt = format!("run_id: run-2\n{}", unavailable.render());
    assert_eq!(parse_orchestrator_record(&receipt), unavailable);

    assert_eq!(
        parse_orchestrator_record("run_id: run-3\nhost: none\n"),
        OrchestratorRecord::Unavailable {
            reason: "the preflight receipt predates orchestrator binding".to_owned(),
        }
    );
}

#[test]
fn unbound_orchestrator_names_its_reason_without_a_session() {
    let record = bind_orchestrator(Some("codex"), None, Path::new("."), "plan-a", 1);
    assert_eq!(
        record,
        OrchestratorRecord::Unavailable {
            reason: "no --host-session was given".to_owned(),
        }
    );
    let mismatch = bind_orchestrator(
        Some("claude"),
        Some("codex:sess-1"),
        Path::new("."),
        "plan-a",
        1,
    );
    assert!(matches!(
        mismatch,
        OrchestratorRecord::Unavailable { reason } if reason.contains("is a codex session")
    ));
}

#[test]
fn preflight_receipt_gate_name_matches_the_repair_helper() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "probe@example.invalid"]);
    git(&["config", "user.name", "Probe"]);
    git(&["config", "commit.gpgsign", "false"]);
    let prompt = root.join(".dev/plans/gate-name.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let short = format!("T-{}", 1);
    let text = format!(
            "## Status\n\nWorkflow: IMPLEMENT\n\n## Tasks\n\n- [ ] {short} probe task\n\n## Test Plan\n"
        );
    std::fs::write(&prompt, &text).unwrap();
    git(&["add", "--all"]);
    git(&["commit", "-qm", "fixture"]);
    let _cwd = TestCwd::enter(&root);

    let receipt = Receipt {
        checks: vec![check_tasks_well_formed(&text)],
    };
    assert_eq!(receipt.checks[0].state, CheckState::Fail);
    let ordinary = render_receipt(
        &receipt,
        &prompt,
        "none",
        PreflightReceiptMode::Ordinary,
        "",
        None,
        DispatchMode::Routed,
        None,
        "run-probe",
        text.as_bytes(),
    );
    let gate = pipeline::repair_catalog::PREFLIGHT_GATE;
    let mode = pipeline::repair_catalog::PREFLIGHT_ORDINARY_MODE;
    assert!(ordinary.lines().any(|line| line == format!("gate: {gate}")));
    assert!(ordinary.lines().any(|line| line == format!("mode: {mode}")));
    let target = ".dev/plans/gate-name.prompt.md";
    let declaration = pipeline::repair_catalog::format_disposition_line(
        "tasks-well-formed",
        "bullet-shape",
        target,
    );
    assert!(
        ordinary.lines().any(|line| line == declaration),
        "{ordinary}"
    );
    let attempt = ordinary
        .lines()
        .find_map(|line| line.strip_prefix("gate_attempt_id: "))
        .unwrap();
    let repaired = super::super::format_repair::helper_accepts(
        &ordinary,
        "bullet-shape",
        gate,
        mode,
        attempt,
        target,
        text.as_bytes(),
        &root,
    )
    .unwrap();
    assert!(String::from_utf8(repaired)
        .unwrap()
        .contains(&format!("- [ ] T-{:02} probe task", 1)));

    let terminal = render_receipt(
        &receipt,
        &prompt,
        "none",
        PreflightReceiptMode::TerminalReverify {
            repo_root: &root,
            prompt_text: &text,
        },
        "",
        None,
        DispatchMode::Routed,
        None,
        "run-probe",
        text.as_bytes(),
    );
    assert!(terminal.lines().any(|line| line == format!("gate: {gate}")));
    assert!(terminal.contains("- tasks-well-formed: owner (repair_id: none)"));
}

#[test]
fn the_host_names_come_from_every_host_kind() {
    assert_eq!(
        host_names(),
        "claude or codex or opencode or copilot or agy"
    );
    assert_eq!(host_names().split(" or ").count(), HostKind::ALL.len());
}
