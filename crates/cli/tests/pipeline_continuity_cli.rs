use pipeline::coordinator::{
    AttemptOwnership, CheckpointKind, CheckpointReceipt, ContinuationProfile, CoordinatorState,
    ExecutionBinding, NextAction, OwnerObservation, SemanticCheckpoint,
};
use pipeline::projection_journal::{Boundary, JournalError, Projection};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Barrier},
    thread,
};
use tempfile::TempDir;

#[path = "common/mod.rs"]
mod common;
use common::test_gal_exe;

fn task(number: u32) -> String {
    format!("T-{number:02}")
}

fn verification_map(task_id: &str) -> String {
    format!(
        "## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task_id} | unit | cargo test -p gal-cli --test pipeline_continuity_cli | pass | TESTER | test output |\n| {task_id} | cli | cargo test -p gal-cli --test pipeline_continuity_cli | pass | TESTER | test output |\n"
    )
}

fn add_verification_contract(prompt: String, task_id: &str) -> String {
    let task_prefix = format!("- [ ] {task_id} —");
    let line_end = prompt
        .find(&task_prefix)
        .and_then(|start| prompt[start..].find('\n').map(|offset| start + offset))
        .expect("fixture task row exists");
    let mut prompt = prompt;
    prompt.insert_str(
        line_end,
        "\n  - **Verification Impact**: {\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":true,\"cross_boundary\":false}",
    );
    let map = verification_map(task_id);
    prompt.replace("## Test Plan", &format!("{map}\n## Test Plan"))
}

fn run(root: &Path, prompt: &Path, extra: &[&str]) -> std::process::Output {
    common::gal_command!("pipeline")
        .current_dir(root)
        .args(["--require-codex-stop-v1", prompt.to_str().unwrap()])
        .args(extra)
        .output()
        .unwrap()
}

fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

fn documentation_fixture() -> (TempDir, PathBuf, String) {
    documentation_fixture_with_bound_paths(&["docs/"])
}

fn documentation_fixture_with_bound_paths(paths: &[&str]) -> (TempDir, PathBuf, String) {
    let repo = TempDir::new_in(gal_foundation::paths::user_home().unwrap()).unwrap();
    init_git_repo(repo.path());
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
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
    git(&["checkout", "-B", "main"]);
    fs::create_dir_all(repo.path().join(".dev/plans")).unwrap();
    fs::create_dir_all(repo.path().join("docs")).unwrap();
    fs::write(
        repo.path().join(".gitignore"),
        ".dev/pipeline/\nhome/\ntarget/\n",
    )
    .unwrap();
    let policy = serde_json::json!({"paths":paths,"command":[["node","--version"]]});
    fs::write(repo.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n").unwrap();
    fs::write(repo.path().join("docs/guide.rst"), "Original guide\n").unwrap();
    let task = tid(1);
    let probe = task.replacen('T', "TP", 1);
    let text = format!(
        "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `docs/guide.rst`\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
    );
    let prompt = repo.path().join(".dev/plans/documentation.prompt.md");
    fs::write(&prompt, &text).unwrap();
    fs::write(prompt.with_file_name("documentation.md"), &text).unwrap();
    fs::write(
        repo.path().join(".dev/state.md"),
        "| documentation | .dev/plans/documentation.prompt.md |\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "fixture base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-b", "documentation"]);
    fs::write(repo.path().join("docs/guide.rst"), "Updated guide\n").unwrap();
    git(&["add", "docs/guide.rst"]);
    git(&["commit", "-q", "-m", "update guide"]);
    let head = git(&["rev-parse", "HEAD"]);
    fs::write(
        &prompt,
        text.replace(
            "Task Base Commit: pending",
            &format!("Task Base Commit: {base}"),
        )
        .replace(
            "Task Final Commit: pending",
            &format!("Task Final Commit: {head}"),
        ),
    )
    .unwrap();
    let root = repo.path().join(".dev/pipeline/documentation");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("preflight.receipt.md"),
        "host: none\ndispatch_mode: routed\nrun_id: documentation-run\n",
    )
    .unwrap();
    let content = serde_json::json!({"documentation_binding":{"candidate_head":base,"integration_head":base,"common_base":base,"policy_sha256":hash(&serde_json::to_vec(&policy).unwrap()),"prompt_snapshot":text,"source_snapshot":text}});
    let store = pipeline::report::EvidenceStore::open(&repo.path().join(".git")).unwrap();
    store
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
    (repo, prompt, task)
}

fn documentation_test_entry(repo: &Path, prompt: &Path, task: &str) -> std::process::Output {
    common::gal_command!("pipeline")
        .current_dir(repo)
        .env("HOME", repo.join("home"))
        .env("USERPROFILE", repo.join("home"))
        .args([prompt.to_str().unwrap(), "--phase", "test", "--task", task])
        .output()
        .unwrap()
}

fn documentation_receipt(repo: &Path, exit_code: i32) -> serde_json::Value {
    let root = repo.join(".dev/pipeline/documentation");
    let action: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("documentation-action.json")).unwrap()).unwrap();
    let checkpoint = &action["checkpoint"];
    let output = Command::new("node").arg("--version").output().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    serde_json::json!({"receipt_id":"documentation-receipt","checkpoint_id":checkpoint["checkpoint_id"],"revision":checkpoint["revision"],"prompt_sha256":checkpoint["prompt_sha256"],"execution_binding_sha256":checkpoint["execution_binding_sha256"],"commit":checkpoint["commit"],"accepted":true,
        "documentation":{"selection":action["selection"],"checks":[{"check_id":action["selection"]["checks"][0],"command":["node","--version"],"exit_code":exit_code,"output":output,"output_sha256":hash(output.as_bytes())}]}})
}

#[test]
fn documentation_direct_test_retains_failed_checks_and_advances_only_on_bound_evidence() {
    let (repo, prompt, task) = documentation_fixture();
    let root = repo.path().join(".dev/pipeline/documentation");
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("orchestrator-documentation-check"));
    let before = fs::read(root.join("documentation-state.json")).unwrap();
    let failed = documentation_receipt(repo.path(), 7);
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&failed).unwrap(),
    )
    .unwrap();
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(!output.status.success());
    assert_refused_for(
        &output,
        "documentation check missing, failed, duplicated, or output hash mismatch",
    );
    assert_eq!(
        before,
        fs::read(root.join("documentation-state.json")).unwrap()
    );
    assert!(!root
        .join(&task)
        .join("documentation-accepted.json")
        .exists());
    let valid = documentation_receipt(repo.path(), 0);
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("next=audit"));
    let state: CoordinatorState =
        serde_json::from_slice(&fs::read(root.join("documentation-state.json")).unwrap()).unwrap();
    assert_eq!(state.phase, "audit");
    assert_eq!(state.retry.attempt, 0);
    assert_eq!(
        state.consumed_checkpoint_receipts,
        ["documentation-receipt"]
    );
    assert!(
        !walkdir(&root).iter().any(|(path, _)| path.ends_with(".log")
            || path.contains("regression-")
            || path.ends_with("test.receipt.md"))
    );
    let page = pipeline::report::EvidenceStore::open(&repo.path().join(".git"))
        .unwrap()
        .list_page("documentation-run", None, 100)
        .unwrap();
    assert!(
        page.entries.len() >= 4,
        "failed checks and accepted checks must remain immutable"
    );
}

#[test]
fn documentation_guarded_checkpoint_rejects_stale_foreign_and_replayed_receipts() {
    let (repo, prompt, task) = documentation_fixture();
    let root = repo.path().join(".dev/pipeline/documentation");
    assert!(documentation_test_entry(repo.path(), &prompt, &task)
        .status
        .success());
    let legacy = root.join("documentation-state.json");
    let coordinator = root.join("coordinator.json");
    fs::rename(&legacy, &coordinator).unwrap();
    let valid = documentation_receipt(repo.path(), 0);
    for field in ["revision", "commit", "run_id", "command", "output_sha256"] {
        let mut invalid = valid.clone();
        match field {
            "revision" => invalid["revision"] = serde_json::json!(999),
            "commit" => invalid["commit"] = serde_json::json!("foreign"),
            "run_id" => {
                invalid["documentation"]["selection"]["run_id"] = serde_json::json!("foreign")
            }
            "command" => {
                invalid["documentation"]["checks"][0]["command"] =
                    serde_json::json!(["node", "other"])
            }
            _ => {
                invalid["documentation"]["checks"][0]["output_sha256"] = serde_json::json!("wrong")
            }
        }
        fs::write(
            root.join("orchestrator-receipt.json"),
            serde_json::to_vec(&invalid).unwrap(),
        )
        .unwrap();
        let before = fs::read(&coordinator).unwrap();
        let output = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
        assert!(!output.status.success(), "{field}");
        let reason = match field {
            "revision" => "CheckpointMismatch",
            "commit" | "run_id" => "documentation evidence binding mismatch",
            _ => "documentation check missing, failed, duplicated, or output hash mismatch",
        };
        assert_refused_for(&output, reason);
        assert_eq!(before, fs::read(&coordinator).unwrap(), "{field}");
    }
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    let output = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state: CoordinatorState = serde_json::from_slice(&fs::read(&coordinator).unwrap()).unwrap();
    assert_eq!(state.phase, "audit");
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    let before = fs::read(&coordinator).unwrap();
    assert!(!run(repo.path(), &prompt, &["--submit-checkpoint-receipt"])
        .status
        .success());
    assert_eq!(before, fs::read(&coordinator).unwrap());
}

#[test]
fn documentation_policy_digest_mismatch_keeps_in_scope_changes_on_full_verification() {
    let (repo, prompt, task) = documentation_fixture_with_bound_paths(&["docs/", "README.rst"]);
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("DOCUMENTATION_ACTION"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!repo
        .path()
        .join(".dev/pipeline/documentation/documentation-action.json")
        .exists());
}

#[test]
fn documentation_project_history_mismatch_keeps_in_scope_changes_on_full_verification() {
    let (repo, prompt, task) = documentation_fixture_with_bound_paths(&["docs/", "README.rst"]);
    let project = repo.path().join(".dev/project.md");
    fs::write(
        &project,
        fs::read_to_string(&project)
            .unwrap()
            .replace("[\"docs/\"]", "[\"docs/\",\"README.rst\"]"),
    )
    .unwrap();
    let output = Command::new("git")
        .current_dir(repo.path())
        .args(["update-index", "--assume-unchanged", ".dev/project.md"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = Command::new("git")
        .current_dir(repo.path())
        .args(["diff", "HEAD", "--", ".dev/project.md"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());

    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("DOCUMENTATION_ACTION"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!repo
        .path()
        .join(".dev/pipeline/documentation/documentation-action.json")
        .exists());
}

// Each change below must keep the full verification and offer no documentation action.
fn check_full_verification_after(change: &str) {
    let (repo, prompt, task) = documentation_fixture();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{change}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    match change {
        "transient-reader" => {
            fs::write(repo.path().join("reader.rs"), "fn read_guide() {}\n").unwrap();
            git(&["add", "reader.rs"]);
            git(&["commit", "-q", "-m", "add reader"]);
            git(&["rm", "reader.rs"]);
            git(&["commit", "-q", "-m", "remove reader"]);
        }
        "integration-reader" => {
            git(&["checkout", "main"]);
            fs::write(repo.path().join("reader.rs"), "fn read_guide() {}\n").unwrap();
            git(&["add", "reader.rs"]);
            git(&["commit", "-q", "-m", "add integration reader"]);
            git(&["checkout", "documentation"]);
        }
        "rename" => {
            git(&["mv", "docs/guide.rst", "reader.rs"]);
            git(&["commit", "-q", "-m", "rename outside docs"]);
        }
        "executable" => {
            git(&["update-index", "--chmod=+x", "docs/guide.rst"]);
            git(&["commit", "-q", "-m", "change executable mode"]);
        }
        "config" => {
            let project = repo.path().join(".dev/project.md");
            fs::write(
                &project,
                fs::read_to_string(&project)
                    .unwrap()
                    .replace("docs/", "other/"),
            )
            .unwrap();
            git(&["add", ".dev/project.md"]);
            git(&["commit", "-q", "-m", "change policy"]);
        }
        _ => {
            fs::write(
                &prompt,
                fs::read_to_string(&prompt)
                    .unwrap()
                    .replace("Update the guide.", "Change the acceptance contract."),
            )
            .unwrap();
        }
    }
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("DOCUMENTATION_ACTION"),
        "{change}"
    );
    assert!(
        !repo
            .path()
            .join(".dev/pipeline/documentation/documentation-action.json")
            .exists(),
        "{change}"
    );
}

#[test]
fn documentation_full_verification_is_kept_after_a_transient_reader_commit() {
    check_full_verification_after("transient-reader");
}

#[test]
fn documentation_full_verification_is_kept_after_a_reader_on_the_integration_branch() {
    check_full_verification_after("integration-reader");
}

#[test]
fn documentation_full_verification_is_kept_after_a_rename_outside_the_documentation_paths() {
    check_full_verification_after("rename");
}

#[test]
fn documentation_full_verification_is_kept_after_an_executable_mode_change() {
    check_full_verification_after("executable");
}

#[test]
fn documentation_full_verification_is_kept_after_a_policy_change() {
    check_full_verification_after("config");
}

#[test]
fn documentation_full_verification_is_kept_after_a_changed_acceptance_contract() {
    check_full_verification_after("contract");
}

#[test]
fn documentation_converge_rechecks_consumed_evidence_after_state_recording() {
    let (repo, prompt, task) = documentation_fixture();
    let root = repo.path().join(".dev/pipeline/documentation");
    assert!(documentation_test_entry(repo.path(), &prompt, &task)
        .status
        .success());
    let valid = documentation_receipt(repo.path(), 0);
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    assert!(documentation_test_entry(repo.path(), &prompt, &task)
        .status
        .success());
    let head = valid["commit"].as_str().unwrap();
    let checked = fs::read_to_string(&prompt)
        .unwrap()
        .replace(
            &format!("- [ ] {task} — Update the guide"),
            &format!("- [x] {task} — Update the guide *({head})*"),
        )
        .replace(&format!("Current Task: {task}"), "Current Task: —");
    fs::write(&prompt, &checked).unwrap();
    fs::write(prompt.with_file_name("documentation.md"), &checked).unwrap();
    for phase in ["implement", "audit"] {
        fs::write(root.join(&task).join(format!("20261114-000000-000000-{task}-{phase}.log")), format!("GAL-DISPATCH-LOG v1\nevidence_contract: v1\nexecutor: codex\ntask_id: {task}\nphase: {phase}\ntimestamp_start: 2026-11-14T00:00:00Z\nterminal_state: completed\n---STDOUT---\n")).unwrap();
    }
    let converge = || {
        common::gal_command!("pipeline-converge-check")
            .current_dir(repo.path())
            .args([prompt.to_str().unwrap(), "--task", &task])
            .output()
            .unwrap()
    };
    let output = converge();
    let receipt = fs::read_to_string(
        root.join(&task)
            .join(format!("{task}-converge-check.receipt.md")),
    )
    .unwrap();
    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("documentation-verified"), "{receipt}");
    let pointer = root.join(&task).join("documentation-accepted.json");
    let original = fs::read(&pointer).unwrap();
    fs::write(
        &pointer,
        b"{\"run_id\":\"foreign\",\"event_id\":\"foreign\"}",
    )
    .unwrap();
    assert!(!converge().status.success());
    assert_converge_row(&root.join(&task), &task, "foreign documentation run");
    fs::write(&pointer, original).unwrap();
    fs::write(
        repo.path().join("docs/guide.rst"),
        "Changed after verification\n",
    )
    .unwrap();
    assert!(!converge().status.success());
    assert_converge_row(
        &root.join(&task),
        &task,
        "documentation evidence is stale or scope is no longer eligible",
    );
}

#[test]
fn guarded_status_is_read_only_and_continuations_require_unambiguous_arguments() {
    let repo = TempDir::new().unwrap();
    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let first = task(1);
    fs::write(&prompt, format!("## Tasks\n- [ ] {first}\n")).unwrap();
    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let mut state = CoordinatorState::new_legacy("continuity", "hash", &first, "implement");
    state.profile = ContinuationProfile::CodexStopV1;
    let coordinator = root.join("coordinator.json");
    fs::write(&coordinator, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    fs::write(root.join("marker"), b"unchanged").unwrap();
    let before: Vec<_> = walkdir(&root)
        .into_iter()
        .map(|(name, bytes)| (name, hash(&bytes)))
        .collect();

    for (action, expected) in [
        ("--status", "profile=CodexStopV1"),
        ("--submit-checkpoint-receipt", "checkpoint receipt missing"),
    ] {
        let output = run(repo.path(), &prompt, &[action]);
        if action == "--status" {
            assert_eq!(output.status.code(), Some(0));
            let status = String::from_utf8_lossy(&output.stdout);
            assert!(status.contains(expected));
            assert!(status.len() <= 512);
            println!("status-length-bytes={}", status.trim_end().len());
        } else {
            assert_ne!(output.status.code(), Some(64));
            assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        }
    }
    let after: Vec<_> = walkdir(&root)
        .into_iter()
        .map(|(name, bytes)| (name, hash(&bytes)))
        .collect();
    println!("status-file-hashes-before={before:?}");
    println!("status-file-hashes-after={after:?}");
    assert_eq!(before, after, "status must not mutate plan-root files");

    for extra in [
        vec!["--bogus"],
        vec!["--status", "--resume"],
        vec!["--resume"],
        vec!["--resume", "--task", first.as_str()],
    ] {
        let output = run(repo.path(), &prompt, &extra);
        assert_eq!(output.status.code(), Some(64), "args: {extra:?}");
    }
    let output = run(
        repo.path(),
        &prompt,
        &["--resume", "--task", first.as_str(), "--phase", "test"],
    );
    assert_ne!(
        output.status.code(),
        Some(0),
        "resume must fail closed when a fresh entry latch cannot pass"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("resume entry latch did not pass"));
}

fn bind_fixture(state: &mut CoordinatorState, root: &Path) -> String {
    let executable = fs::canonicalize(test_gal_exe()).unwrap();
    // Same path form as the guarded entry writer: no Windows verbatim prefix.
    let binding_path_text = |path: &Path| {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .replace('\\', "/")
    };
    let binding = ExecutionBinding {
        version: ExecutionBinding::VERSION,
        binding_scope: format!("coordinator:{}", state.plan_scope),
        worktree_root: binding_path_text(&fs::canonicalize(root).unwrap()),
        executable_path: binding_path_text(&executable),
        executable_sha256: hash(&fs::read(executable).unwrap()),
    };
    let digest = binding.digest().unwrap();
    state.guarded_entry(binding).unwrap();
    digest
}

fn fixture_task_id() -> String {
    format!("{}-{:02}", 'T', 1)
}

#[test]
fn design_stop_coordinator_revision_survives_serialized_restart() {
    let repo = TempDir::new().unwrap();
    let task = fixture_task_id();
    let mut state = CoordinatorState::new_legacy("continuity", "prompt-hash", &task, "audit");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, repo.path());
    let before = serde_json::to_vec_pretty(&state).unwrap();
    let event = state
        .bind_design_stop("design-defect:gate=contract;premise=retry;rounds=1-2")
        .unwrap();
    state.record_design_stop(event).unwrap();
    let after = serde_json::to_vec_pretty(&state).unwrap();
    let path = repo.path().join("coordinator.json");
    fs::write(&path, &after).unwrap();
    let restarted: CoordinatorState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    println!(
        "coordinator-before={} coordinator-after={}",
        String::from_utf8_lossy(&before),
        String::from_utf8_lossy(&after)
    );
    assert!(restarted.revision > 0);
    assert_eq!(
        restarted.next_action,
        NextAction::Blocked {
            reason: "design-defect:gate=contract;premise=retry;rounds=1-2".into(),
        }
    );
    assert_eq!(restarted.design_stop.unwrap().revision, restarted.revision);
}

#[test]
fn design_stop_restart_cannot_resume_or_create_a_dispatch_attempt() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    let task = fixture_task_id();
    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    fs::write(
        &prompt,
        format!("## Tasks\n- [ ] {task}\n\n## Status\nCurrent Task: {task}\n"),
    )
    .unwrap();

    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let coordinator = root.join("coordinator.json");
    let mut state = CoordinatorState::new_legacy("continuity", "prompt-hash", &task, "audit");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, &root);
    let event = state
        .bind_design_stop("design-defect:gate=contract;premise=retry;rounds=1-2")
        .unwrap();
    state.record_design_stop(event).unwrap();
    let before = serde_json::to_vec_pretty(&state).unwrap();
    let before_path = root.join("coordinator.before.json");
    fs::write(&before_path, &before).unwrap();
    fs::write(&coordinator, &before).unwrap();

    let output = run(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task, "--phase", "audit"],
    );
    fs::write(root.join("resume.stdout.txt"), &output.stdout).unwrap();
    let after = fs::read(&coordinator).unwrap();
    let restarted: CoordinatorState = serde_json::from_slice(&after).unwrap();
    assert_eq!(
        fs::read(&before_path).unwrap(),
        after,
        "resume must preserve the coordinator JSON for a persisted design stop"
    );
    assert!(matches!(
        restarted.next_action,
        NextAction::Blocked { ref reason } if reason.starts_with("design-defect:")
    ));
    assert_eq!(
        fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".log"))
            .count(),
        0,
        "resume must not create a dispatch log"
    );
    assert!(
        !output.status.success()
            || String::from_utf8_lossy(&output.stdout).contains("design-defect"),
        "resume must expose or reject the persisted design stop: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_refused_for(&output, "resume entry latch did not pass");
}

#[test]
fn safe_rebind_barriers_and_worktree_bindings_preserve_prior_evidence() {
    let repo = TempDir::new().unwrap();
    let source_a = repo.path().join("source-a");
    let source_b = repo.path().join("source-b");
    let downstream = repo.path().join("downstream");
    for path in [&source_a, &source_b, &downstream] {
        fs::create_dir_all(path).unwrap();
    }
    let old_executable = fs::canonicalize(test_gal_exe()).unwrap();
    let make_binding = |worktree: &Path, marker: &str| ExecutionBinding {
        version: ExecutionBinding::VERSION,
        binding_scope: format!("coordinator:{marker}"),
        worktree_root: fs::canonicalize(worktree)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/"),
        executable_path: old_executable.to_string_lossy().replace('\\', "/"),
        executable_sha256: hash(&fs::read(&old_executable).unwrap()),
    };

    let downstream_files = [
        ("executable", b"paused-downstream-executable".to_vec()),
        ("coordinator", b"paused-downstream-coordinator".to_vec()),
        ("checkpoint", b"paused-downstream-checkpoint".to_vec()),
        ("receipt", b"paused-downstream-receipt".to_vec()),
        ("shared-sentinel", b"shared-root-sentinel".to_vec()),
    ];
    for (name, bytes) in &downstream_files {
        fs::write(downstream.join(name), bytes).unwrap();
    }
    let downstream_before: Vec<_> = downstream_files
        .iter()
        .map(|(name, _)| fs::read(downstream.join(name)).unwrap())
        .collect();

    let rejected_states = [
        "active-attempt",
        "unconsumed-checkpoint",
        "unrecovered-projection-journal",
    ];
    for barrier in rejected_states {
        let mut state = CoordinatorState::new_legacy("continuity", "prompt", "task", "implement");
        state.profile = ContinuationProfile::CodexStopV1;
        state
            .guarded_entry(make_binding(&source_a, "source-a"))
            .unwrap();
        match barrier {
            "active-attempt" => {
                state.claim_attempt("attempt-a".into()).unwrap();
            }
            "unconsumed-checkpoint" => {
                state
                    .checkpoint("checkpoint-a".into(), CheckpointKind::TaskQuality, None)
                    .unwrap();
            }
            _ => state.pending_projection_id = Some("projection-a".into()),
        }
        let bytes_before = serde_json::to_vec(&state).unwrap();
        assert!(state
            .guarded_entry(make_binding(&source_b, "source-b"))
            .is_err());
        assert_eq!(
            serde_json::to_vec(&state).unwrap(),
            bytes_before,
            "rejected {barrier} rebind mutated state"
        );
        println!("rebind-barrier={barrier}; result=rejected; generation=unchanged");
    }

    let mut state = CoordinatorState::new_legacy("continuity", "prompt", "task", "implement");
    state.profile = ContinuationProfile::CodexStopV1;
    let old_digest = state
        .guarded_entry(make_binding(&source_a, "source-a"))
        .unwrap();
    let old_revision = state.revision;
    let old_generation = serde_json::to_vec(&state).unwrap();
    let old_generation_path = repo.path().join("generation-1.json");
    fs::write(&old_generation_path, &old_generation).unwrap();
    let new_digest = state
        .guarded_entry(make_binding(&source_b, "source-b"))
        .unwrap();
    assert_ne!(old_digest, new_digest);
    assert_eq!(state.revision, old_revision + 1);
    assert_eq!(fs::read(&old_generation_path).unwrap(), old_generation);
    assert_eq!(
        state.execution_binding.as_ref().unwrap().worktree_root,
        make_binding(&source_b, "source-b").worktree_root
    );

    let barrier = Arc::new(Barrier::new(3));
    let start = |binding: ExecutionBinding, marker: &'static str, barrier: Arc<Barrier>| {
        thread::spawn(move || {
            let mut state =
                CoordinatorState::new_legacy("continuity", "prompt", "task", "implement");
            state.profile = ContinuationProfile::CodexStopV1;
            println!("barrier-timeline={marker}:ready");
            barrier.wait();
            println!("barrier-timeline={marker}:entry-start");
            let generation = state.guarded_entry(binding).unwrap();
            println!(
                "barrier-timeline={marker}:entry-bound;revision={}",
                state.revision
            );
            (generation, state)
        })
    };
    let a = start(
        make_binding(&source_a, "source-a"),
        "source-a",
        barrier.clone(),
    );
    let b = start(
        make_binding(&source_b, "source-b"),
        "source-b",
        barrier.clone(),
    );
    println!("barrier-timeline=orchestrator:release");
    barrier.wait();
    let (generation_a, concurrent_a) = a.join().unwrap();
    let (generation_b, concurrent_b) = b.join().unwrap();
    assert_ne!(generation_a, generation_b);
    assert_ne!(
        concurrent_a.execution_binding,
        concurrent_b.execution_binding
    );
    let downstream_after: Vec<_> = downstream_files
        .iter()
        .map(|(name, _)| fs::read(downstream.join(name)).unwrap())
        .collect();
    assert_eq!(
        downstream_before, downstream_after,
        "source worktree binds changed paused downstream/shared bytes"
    );
    println!(
        "rebind-generation={old_revision}->{}; old-generation-bytes=unchanged",
        state.revision
    );
    println!(
        "source-worktrees=2; paused-downstream=unchanged; executable/coordinator/checkpoint/receipt/shared-sentinel=byte-identical"
    );
}

#[test]
fn handback_emitted_action_strings_round_trip_through_parser() {
    let repo = TempDir::new().unwrap();
    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let first = task(1);
    fs::write(&prompt, format!("## Tasks\n- [ ] {first}\n")).unwrap();
    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let mut state = CoordinatorState::new_legacy("continuity", "hash", &first, "implement");
    state.profile = ContinuationProfile::CodexStopV1;
    let coordinator = root.join("coordinator.json");
    fs::write(&coordinator, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let start_action =
        format!(r#"{{"kind":"start_task","binding":{{"task_id":"{first}","phase":"implement"}}}}"#);
    let resume_action =
        format!(r#"{{"kind":"resume_task","binding":{{"task_id":"{first}","phase":"test"}}}}"#);
    let retry_action = format!(
        r#"{{"kind":"retry_task","binding":{{"task_id":"{first}","phase":"fix","attempt":2}}}}"#
    );
    let await_action = r#"{"kind":"await_orchestrator","binding":{"checkpoint_id":"chk-01"}}"#;
    let complete_action = r#"{"kind":"complete","binding":{}}"#;
    let blocked_action = r#"{"kind":"blocked","binding":{"reason":"held"}}"#;
    let recover_action = r#"{"kind":"recover_attempt","binding":{"attempt_id":"a-1"}}"#;
    let action_cases: Vec<(&str, Vec<&str>)> = vec![
        ("start_task => resume", vec![start_action.as_str()]),
        ("resume_task => resume", vec![resume_action.as_str()]),
        ("retry_task => resume", vec![retry_action.as_str()]),
        ("await_orchestrator => submit receipt", vec![await_action]),
        ("complete => status", vec![complete_action]),
        ("blocked => status", vec![blocked_action]),
    ];

    for (mapping, action_args) in action_cases {
        let output = run(repo.path(), &prompt, &action_args);
        println!(
            "parsed-action={mapping}; exit-code={:?}",
            output.status.code()
        );
        assert_ne!(
            output.status.code(),
            Some(64),
            "action string '{action_args:?}' must parse into a continuation action instead of exiting with usage error 64: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let output = run(repo.path(), &prompt, &[recover_action]);
    println!(
        "parsed-action=recover_attempt => rejected; exit-code={:?}",
        output.status.code()
    );
    assert_eq!(output.status.code(), Some(64));
    let missing_phase = format!(r#"{{"kind":"start_task","binding":{{"task_id":"{first}"}}}}"#);
    for invalid in [
        r#"{"kind":"unknown","binding":{}}"#,
        missing_phase.as_str(),
        r#"{"kind":"resume_task","binding":{"phase":"test"}}"#,
    ] {
        let output = run(repo.path(), &prompt, &[invalid]);
        println!(
            "parsed-action=invalid => rejected; exit-code={:?}",
            output.status.code()
        );
        assert_eq!(output.status.code(), Some(64), "action: {invalid}");
    }
    let output = run(repo.path(), &prompt, &[resume_action.as_str(), "--status"]);
    println!(
        "parsed-action=ambiguous => rejected; exit-code={:?}",
        output.status.code()
    );
    assert_eq!(
        output.status.code(),
        Some(64),
        "mixed actions must be rejected"
    );
}

fn init_git_repo(path: &Path) {
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "test"],
        vec!["config", "commit.gpgsign", "false"],
    ] {
        assert!(Command::new("git")
            .current_dir(path)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
}

fn write_empty_cargo_package(path: &Path) {
    fs::write(
        path.join("Cargo.toml"),
        "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(path.join("src")).unwrap();
    fs::write(path.join("src/lib.rs"), "").unwrap();
    let lock = Command::new("cargo")
        .current_dir(path)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
}

fn commit_owned_package_change(path: &Path) -> String {
    fs::write(
        path.join("src/lib.rs"),
        format!("#[test]\n{} fixture_case() {{}}\n", "fn"),
    )
    .unwrap();
    for args in [
        vec!["add", "."],
        vec!["commit", "-q", "-m", "package change"],
    ] {
        assert!(Command::new("git")
            .current_dir(path)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let output = Command::new("git")
        .current_dir(path)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn checkpoint_receipt_submission_and_resume_through_entry_latch() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());

    // Task-quality convention required for receipt validation
    let conv_dir = repo.path().join("plugins/gal-core/conventions");
    fs::create_dir_all(&conv_dir).unwrap();
    fs::write(
        conv_dir.join("task-quality.md"),
        "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
    )
    .unwrap();

    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let task_id = task(1);
    let probe_id = task_id.replacen('T', "TP", 1);
    let prompt_content = format!(
        "# Plan Prompt: Continuity\n\n\
        ## Files to Create or Modify\n\n\
        - `crates/pipeline/src/task_spec.rs`\n\n\
        ## Tasks\n\n\
        - [ ] {task_id} — Task goal description.\n  \
          - Targets: `crates/pipeline/src/task_spec.rs`\n  \
          - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
          - Change: Implement checkpoint receipt submission.\n  \
          - Acceptance: Verifies all checkpoints.\n\n\
        ## Test Plan\n\n\
        | ID | Type | Description | Covers |\n\
        | --- | --- | --- | --- |\n\
        | {probe_id} | integration | Continuity probe | {task_id} |\n\n\
        ## Status\n\n\
        Workflow: IMPLEMENT\n"
    );
    let prompt_content = add_verification_contract(prompt_content, &task_id);
    fs::write(&prompt, &prompt_content).unwrap();

    let state_md = repo.path().join(".dev/state.md");
    fs::write(
        &state_md,
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let head_out = Command::new("git")
        .current_dir(repo.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(head_out.status.success());
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    let prompt_hash = hash(&fs::read(&prompt).unwrap());

    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();

    let mut state =
        CoordinatorState::new_legacy("continuity", prompt_hash.clone(), &task_id, "implement");
    state.profile = ContinuationProfile::CodexStopV1;
    let binding_digest = bind_fixture(&mut state, repo.path());
    state.revision = 1;
    state.checkpoint = Some(SemanticCheckpoint {
        checkpoint_id: "chk-01".into(),
        revision: 1,
        task_id: task_id.clone(),
        phase: "implement".into(),
        prompt_sha256: prompt_hash.clone(),
        execution_binding_sha256: binding_digest.clone(),
        commit: Some(head.clone()),
        kind: CheckpointKind::TaskQuality,
        consumed_receipt_id: None,
    });
    state.next_action = NextAction::AwaitOrchestrator {
        checkpoint_id: "chk-01".into(),
    };
    let coordinator_path = root.join("coordinator.json");
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let authority_files = [coordinator_path.clone(), prompt.clone(), state_md.clone()];
    let get_authority_hashes = || -> Vec<(PathBuf, String)> {
        authority_files
            .iter()
            .map(|p| (p.clone(), hash(&fs::read(p).unwrap())))
            .collect()
    };
    let base_hashes = get_authority_hashes();

    let receipt_path = root.join("orchestrator-receipt.json");

    fs::write(&receipt_path, b"not json at all {[[[").unwrap();
    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert_refused_for(&out, "checkpoint receipt missing or invalid");
    assert_eq!(
        get_authority_hashes(),
        base_hashes,
        "malformed receipt must not alter authority hashes"
    );
    fs::remove_file(&receipt_path).unwrap();

    let wrong_rev_receipt = CheckpointReceipt {
        receipt_id: "rcpt-wrong-rev".into(),
        checkpoint_id: "chk-01".into(),
        revision: 99,
        prompt_sha256: prompt_hash.clone(),
        execution_binding_sha256: binding_digest.clone(),
        commit: Some(head.clone()),
        accepted: true,
    };
    fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&wrong_rev_receipt).unwrap(),
    )
    .unwrap();
    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert_refused_for(&out, "CheckpointMismatch");
    assert_eq!(
        get_authority_hashes(),
        base_hashes,
        "wrong-revision receipt must not alter authority hashes"
    );
    fs::remove_file(&receipt_path).unwrap();

    let wrong_commit_receipt = CheckpointReceipt {
        receipt_id: "rcpt-wrong-commit".into(),
        checkpoint_id: "chk-01".into(),
        revision: 1,
        prompt_sha256: prompt_hash.clone(),
        execution_binding_sha256: binding_digest.clone(),
        commit: Some("0000000000000000000000000000000000000000".into()),
        accepted: true,
    };
    fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&wrong_commit_receipt).unwrap(),
    )
    .unwrap();
    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert_refused_for(
        &out,
        "checkpoint receipt task-quality or commit binding mismatch",
    );
    assert_eq!(
        get_authority_hashes(),
        base_hashes,
        "wrong-commit receipt must not alter authority hashes"
    );
    fs::remove_file(&receipt_path).unwrap();

    let conv_path = conv_dir.join("task-quality.md");
    let conv_backup = conv_dir.join("task-quality.md.bak");
    fs::rename(&conv_path, &conv_backup).unwrap();
    let valid_receipt_tmp = CheckpointReceipt {
        receipt_id: "rcpt-tq-fail".into(),
        checkpoint_id: "chk-01".into(),
        revision: 1,
        prompt_sha256: prompt_hash.clone(),
        execution_binding_sha256: binding_digest.clone(),
        commit: Some(head.clone()),
        accepted: true,
    };
    fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&valid_receipt_tmp).unwrap(),
    )
    .unwrap();
    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert_refused_for(&out, "task-quality receipt validation failed");
    assert_eq!(
        get_authority_hashes(),
        base_hashes,
        "task-quality validation failure must not alter authority hashes"
    );
    fs::remove_file(&receipt_path).unwrap();
    fs::rename(&conv_backup, &conv_path).unwrap();

    let t1 = repo.path().join("proj_t1.txt");
    let t2 = repo.path().join("proj_t2.txt");
    let t3 = repo.path().join("proj_t3.txt");
    fs::write(&t1, b"old-1").unwrap();
    fs::write(&t2, b"old-2").unwrap();
    fs::write(&t3, b"old-3").unwrap();

    let journal_path = root.join("projection-journal.json");
    let _ = pipeline::projection_journal::apply_with_hook(
        &journal_path,
        [
            Projection {
                path: t1.clone(),
                bytes: b"recovered-1".to_vec(),
            },
            Projection {
                path: t2.clone(),
                bytes: b"recovered-2".to_vec(),
            },
            Projection {
                path: t3.clone(),
                bytes: b"recovered-3".to_vec(),
            },
        ],
        |boundary| {
            if boundary == Boundary::TargetReplaced(0) {
                Err(JournalError::Interrupted(boundary))
            } else {
                Ok(())
            }
        },
    );
    assert!(journal_path.exists());
    let j_uncommitted: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(j_uncommitted["committed"], false);

    let valid_receipt = CheckpointReceipt {
        receipt_id: "rcpt-01".into(),
        checkpoint_id: "chk-01".into(),
        revision: 1,
        prompt_sha256: prompt_hash.clone(),
        execution_binding_sha256: binding_digest.clone(),
        commit: Some(head.clone()),
        accepted: true,
    };
    fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&valid_receipt).unwrap(),
    )
    .unwrap();

    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "valid receipt submission must succeed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let j_recovered: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(j_recovered["committed"], true);
    assert_eq!(fs::read(&t1).unwrap(), b"recovered-1");
    assert_eq!(fs::read(&t2).unwrap(), b"recovered-2");
    assert_eq!(fs::read(&t3).unwrap(), b"recovered-3");

    assert!(
        !receipt_path.exists(),
        "orchestrator-receipt.json must be removed upon consumption"
    );
    let updated_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(updated_state.revision, 2);
    assert_eq!(
        updated_state.consumed_checkpoint_receipts,
        vec!["rcpt-01".to_string()]
    );
    assert_eq!(
        updated_state.last_verified_evidence.as_deref(),
        Some("checkpoint:chk-01;receipt:rcpt-01")
    );
    assert_eq!(
        updated_state.next_action,
        NextAction::ResumeTask {
            task_id: task_id.clone(),
            phase: "implement".into(),
        }
    );

    let hashes_after_consumption = get_authority_hashes();
    fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&valid_receipt).unwrap(),
    )
    .unwrap();
    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert_refused_for(&out, "ReceiptReplay");
    assert_eq!(
        get_authority_hashes(),
        hashes_after_consumption,
        "replayed receipt must not alter authority hashes"
    );
    fs::remove_file(&receipt_path).unwrap();

    // 7. Resume through entry latch - fail closed when latch fails
    // Set .dev/state.md to point to an mismatched plan so wrong-plan-guard fails
    fs::write(
        &state_md,
        "# State\n\n| mismatched | .dev/plans/other.prompt.md |\n",
    )
    .unwrap();
    let hashes_before_failing_resume = get_authority_hashes();
    let out = run(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "implement"],
    );
    assert_ne!(out.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("resume entry latch did not pass"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        get_authority_hashes(),
        hashes_before_failing_resume,
        "failing resume must not alter authority hashes"
    );

    let preflight_receipts_after_fail: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("resume-preflight-")
        })
        .collect();
    assert_eq!(
        preflight_receipts_after_fail.len(),
        1,
        "exactly one preflight receipt after failed resume"
    );
    let fail_preflight_text = fs::read_to_string(preflight_receipts_after_fail[0].path()).unwrap();
    assert!(
        fail_preflight_text.contains("overall: fail"),
        "failing resume preflight receipt must show overall: fail"
    );

    // 8. Resume through entry latch - a passing fix resume runs one implement provider start with --fix
    // Restore matching state.md
    fs::write(
        &state_md,
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();
    // The fix segment needs one OPEN Retry Handoff in the prompt and a committed
    // target file. Commit that setup, then rebind the coordinator to the new prompt.
    let handoff_prompt = format!(
        "{prompt_content}\n### Handoff Notes\n\n#### Retry Handoff — {task_id} / TEST\n\n- Status: OPEN\n- Problem: test assertion failed\n- Next human step: repair the failing test in the allowlisted file.\n"
    );
    fs::write(&prompt, &handoff_prompt).unwrap();
    fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();
    let target_dir = repo.path().join("crates/pipeline/src");
    fs::create_dir_all(&target_dir).unwrap();
    fs::write(target_dir.join("task_spec.rs"), b"// original content\n").unwrap();
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "setup: open fix handoff"])
        .status()
        .unwrap()
        .success());
    let mut coordinator: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    coordinator.prompt_sha256 = hash(&fs::read(&prompt).unwrap());
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&coordinator).unwrap(),
    )
    .unwrap();

    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{
        "executorRouting": {
            "executors": { "agy": "gemini-2.5-pro" },
            "pipeline": {
                "CODER": { "executor": "agy" }
            }
        }
    }"#,
    )
    .unwrap();
    let fixture_dir = ensure_fixture_executor();
    let mut paths = vec![fixture_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    let home_str = user_home.path().as_os_str();
    let key_str = std::ffi::OsStr::new("mock-gemini-key");
    let envs: [(&str, &std::ffi::OsStr); 4] = [
        ("USERPROFILE", home_str),
        ("HOME", home_str),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", key_str),
    ];
    let task_log_dir = root.join(&task_id);
    let count_logs = || -> usize {
        if !task_log_dir.exists() {
            return 0;
        }
        fs::read_dir(&task_log_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .count()
    };

    let logs_before_fix = count_logs();
    let out = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "fix"],
        &envs,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "passing fix resume must succeed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert_eq!(
        count_logs(),
        logs_before_fix + 1,
        "exactly one provider start for the fix segment"
    );
    let log_file = fs::read_dir(&task_log_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .unwrap();
    let log_content = fs::read_to_string(log_file.path()).unwrap();
    assert!(
        log_content.contains("terminal_state:  completed"),
        "executor log must show completed: {log_content}"
    );
    assert!(
        log_content.contains("phase:           implement"),
        "fix segment must dispatch the implement phase: {log_content}"
    );

    let resumed_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(resumed_state.phase, "test");
    assert_eq!(
        resumed_state.next_action,
        NextAction::StartTask {
            task_id: task_id.clone(),
            phase: "test".into(),
        }
    );
    assert!(resumed_state.active_attempt.is_none());
    assert!(
        resumed_state
            .last_verified_evidence
            .as_ref()
            .is_some_and(
                |e| e.starts_with("implement-fix-dispatch:") && e.contains("boundary:pass")
            ),
        "fix segment must record implement-fix-dispatch evidence: {:?}",
        resumed_state.last_verified_evidence
    );
    assert_eq!(resumed_state.revision, 6);

    let preflight_receipts_after_pass: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("resume-preflight-")
        })
        .collect();
    assert_eq!(
        preflight_receipts_after_pass.len(),
        2,
        "must have both failed and fresh passing preflight receipts"
    );
    let has_passing_preflight = preflight_receipts_after_pass.iter().any(|r| {
        fs::read_to_string(r.path())
            .unwrap()
            .contains("overall: pass")
    });
    assert!(
        has_passing_preflight,
        "a fresh preflight receipt must show overall: pass"
    );
}

/// Build a committed repo with one OPEN TEST retry handoff and a guarded
/// coordinator resuming the `fix` phase. Returns the repo, the prompt path,
/// and the coordinator path.
fn open_fix_fixture(task_id: &str) -> (TempDir, PathBuf, PathBuf) {
    open_fix_fixture_with_map(task_id, false)
}

fn open_fix_fixture_with_map(
    task_id: &str,
    include_verification_map: bool,
) -> (TempDir, PathBuf, PathBuf) {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();

    let conv_dir = repo.path().join("plugins/gal-core/conventions");
    fs::create_dir_all(&conv_dir).unwrap();
    fs::write(
        conv_dir.join("task-quality.md"),
        "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
    )
    .unwrap();
    let agents_dir = repo.path().join("plugins/gal-core/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(
        agents_dir.join("golem-implementer.agent.md"),
        "---\nname: golem-implementer\n---\n",
    )
    .unwrap();
    let target_dir = repo.path().join("crates/pipeline/src");
    fs::create_dir_all(&target_dir).unwrap();
    fs::write(target_dir.join("task_spec.rs"), b"// original content\n").unwrap();

    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let probe_id = task_id.replacen('T', "TP", 1);
    let prompt_content = format!(
        "# Plan Prompt: Continuity\n\n\
            ## Files to Create or Modify\n\n\
            - `crates/pipeline/src/task_spec.rs`\n\n\
            ## Tasks\n\n\
            - [ ] {task_id} — Task goal description.\n  \
              - Targets: `crates/pipeline/src/task_spec.rs`\n  \
              - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
              - Change: Repair the failing test.\n  \
              - Acceptance: Verifies the fix segment.\n\n\
            ## Test Plan\n\n\
            | ID | Type | Description | Covers |\n\
            | --- | --- | --- | --- |\n\
            | {probe_id} | integration | Continuity probe | {task_id} |\n\n\
            ## Status\n\n\
            Workflow: IMPLEMENT\n\n\
            ### Handoff Notes\n\n\
            #### Retry Handoff — {task_id} / TEST\n\n\
            - Status: OPEN\n\
            - Problem: test assertion failed\n\
            - Next human step: repair the failing test in the allowlisted file.\n"
    );
    let prompt_content = if include_verification_map {
        add_verification_contract(prompt_content, task_id)
    } else {
        prompt_content
    };
    fs::write(&prompt, prompt_content).unwrap();
    fs::write(
        repo.path().join(".dev/state.md"),
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let prompt_hash = hash(&fs::read(&prompt).unwrap());
    let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, task_id, "fix");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, repo.path());
    state.revision = 1;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.to_string(),
        phase: "fix".into(),
    };
    let coordinator_path = root.join("coordinator.json");
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
    (repo, prompt, coordinator_path)
}

#[test]
fn guarded_fix_phase_refuses_at_ceiling_and_records_failed_dispatch() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) = open_fix_fixture_with_map(&task_id, true);
    let root = repo.path().join(".dev/pipeline/continuity");
    let task_log_dir = root.join(&task_id);
    let count_logs = || -> usize {
        if !task_log_dir.exists() {
            return 0;
        }
        fs::read_dir(&task_log_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .count()
    };
    let read_state = || -> CoordinatorState {
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap()
    };
    let write_state = |state: &CoordinatorState| {
        fs::write(&coordinator_path, serde_json::to_vec_pretty(state).unwrap()).unwrap();
    };

    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{
        "executorRouting": {
            "executors": { "agy": "gemini-2.5-pro" },
            "pipeline": {
                "CODER": { "executor": "agy" }
            }
        }
    }"#,
    )
    .unwrap();
    let fixture_dir = ensure_fixture_executor();
    let mut paths = vec![fixture_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    let home_str = user_home.path().as_os_str();
    let key_str = std::ffi::OsStr::new("mock-gemini-key");
    let envs: [(&str, &std::ffi::OsStr); 4] = [
        ("USERPROFILE", home_str),
        ("HOME", home_str),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", key_str),
    ];
    let failing_envs: Vec<(&str, &std::ffi::OsStr)> = envs
        .iter()
        .copied()
        .chain([("MOCK_EXIT_FAILURE", std::ffi::OsStr::new("1"))])
        .collect();

    let mut state = read_state();
    state.retry.attempt = 3;
    state.retry.max_attempts = 3;
    write_state(&state);
    let logs_before_ceiling = count_logs();
    let out = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "fix"],
        &envs,
    );
    assert_ne!(out.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("retry limit exhausted; refusing further provider starts"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        count_logs(),
        logs_before_ceiling,
        "zero provider starts at the retry ceiling"
    );
    assert_eq!(
        read_state().next_action,
        NextAction::Blocked {
            reason: "retry-limit-exhausted".into(),
        }
    );

    let mut state = read_state();
    state.retry.attempt = 0;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "fix".into(),
    };
    write_state(&state);
    let logs_before_failure = count_logs();
    let out = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "fix"],
        &failing_envs,
    );
    assert_ne!(
        out.status.code(),
        Some(0),
        "failed fix dispatch must exit non-zero"
    );
    let failed = read_state();
    assert_eq!(
        failed.retry.attempt, 0,
        "an executor failure consumes no retry attempt"
    );
    assert_ne!(
        failed.retry.last_failure.as_deref(),
        Some("fix-dispatch-failed")
    );
    assert!(failed.active_attempt.is_none());
    assert_eq!(
        failed.next_action,
        NextAction::Blocked {
            reason: "executor-failure:fix".into(),
        }
    );
    assert_eq!(
        count_logs(),
        logs_before_failure + 3,
        "one dispatch and two redispatches"
    );
    assert_eq!(
        resend_records(&task_log_dir.join("executor-redispatch/fix/attempt-1")).len(),
        2
    );
    assert!(
        failed.last_verified_evidence.as_ref().is_some_and(|e| e
            .starts_with("implement-fix-dispatch:")
            && e.contains("boundary:skipped")),
        "failed fix dispatch must skip the boundary check: {:?}",
        failed.last_verified_evidence
    );
    assert_ne!(
        failed.next_action,
        NextAction::StartTask {
            task_id: task_id.clone(),
            phase: "test".into(),
        },
        "failed fix dispatch must not start the test phase"
    );
}

#[test]
fn guarded_fix_phase_boundary_failure_raises_widening_bound_to_head() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) = open_fix_fixture_with_map(&task_id, true);
    let root = repo.path().join(".dev/pipeline/continuity");
    let task_log_dir = root.join(&task_id);
    let count_logs = || -> usize {
        if !task_log_dir.exists() {
            return 0;
        }
        fs::read_dir(&task_log_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .count()
    };
    let read_state = || -> CoordinatorState {
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap()
    };

    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{
        "executorRouting": {
            "executors": { "agy": "gemini-2.5-pro" },
            "pipeline": {
                "CODER": { "executor": "agy" }
            }
        }
    }"#,
    )
    .unwrap();
    let fixture_dir = ensure_fixture_executor();
    let mut paths = vec![fixture_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    let home_str = user_home.path().as_os_str();
    let key_str = std::ffi::OsStr::new("mock-gemini-key");
    let unauthorized_path = repo.path().join("crates/pipeline/src/outside_target.txt");
    let touch_str = unauthorized_path.as_os_str();
    let envs: [(&str, &std::ffi::OsStr); 5] = [
        ("USERPROFILE", home_str),
        ("HOME", home_str),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", key_str),
        ("MOCK_TOUCH_FILE", touch_str),
    ];

    let logs_before = count_logs();
    let out = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "fix"],
        &envs,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "failing boundary check in fix resume stops at checkpoint and exits 0: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(count_logs(), logs_before + 1);

    let widening_state = read_state();
    assert_eq!(widening_state.phase, "fix");
    assert!(widening_state.active_attempt.is_none());
    assert!(
        matches!(
            widening_state.checkpoint.as_ref().map(|c| c.kind),
            Some(CheckpointKind::BoundaryWidening)
        ),
        "checkpoint kind must be BoundaryWidening: {:?}",
        widening_state.checkpoint
    );
    let head_out = Command::new("git")
        .current_dir(repo.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    assert_eq!(
        widening_state
            .checkpoint
            .as_ref()
            .and_then(|c| c.commit.clone()),
        Some(head),
        "BoundaryWidening checkpoint must bind to current HEAD"
    );
    let chk_id = widening_state
        .checkpoint
        .as_ref()
        .unwrap()
        .checkpoint_id
        .clone();
    assert_eq!(
        widening_state.next_action,
        NextAction::AwaitOrchestrator {
            checkpoint_id: chk_id
        }
    );
    assert!(
        widening_state
            .last_verified_evidence
            .as_ref()
            .is_some_and(
                |e| e.starts_with("implement-fix-dispatch:") && e.contains("boundary:fail")
            ),
        "last_verified_evidence must record boundary:fail: {:?}",
        widening_state.last_verified_evidence
    );
    assert_boundary_refused(&root, "crates/pipeline/src/outside_target.txt");
}

fn assert_refused_for(output: &std::process::Output, reason: &str) {
    assert!(!output.status.success(), "expected refusal {reason:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(reason),
        "expected refusal {reason:?}: {stderr}"
    );
}

/// The boundary check ran, judged the change, and refused exactly this path. A
/// check that could not read an allowlist reports not-run and fails here.
fn assert_boundary_refused(root: &Path, outside: &str) {
    let receipts: Vec<String> = fs::read_dir(root)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.contains("boundary") && name.ends_with(".receipt.md")
        })
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    assert!(
        receipts.iter().any(
            |text| text.lines().any(|line| line.starts_with("| boundary-")
                && line.contains("| fail |")
                && line.contains("out-of-allowlist")
                && line.contains(outside))
        ),
        "no boundary receipt refuses {outside}: {receipts:?}"
    );
}

/// The converge receipt carries a failed row with this reason.
fn assert_converge_row(task_dir: &Path, task: &str, reason: &str) {
    let receipt =
        fs::read_to_string(task_dir.join(format!("{task}-converge-check.receipt.md"))).unwrap();
    assert!(
        receipt
            .lines()
            .any(|line| line.contains("| fail |") && line.contains(reason)),
        "{reason:?}: {receipt}"
    );
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn walkdir(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walkdir(&path));
        } else {
            out.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                fs::read(path).unwrap(),
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn reconcile_active_attempt_by_exact_process_identity_transitions() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());

    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let task_id = task(1);
    let probe_id = task_id.replacen('T', "TP", 1);
    let prompt_content = format!(
        "# Plan Prompt: Continuity\n\n\
        ## Files to Create or Modify\n\n\
        - `crates/cli/src/commands/pipeline_driver.rs`\n\n\
        ## Tasks\n\n\
        - [ ] {task_id} — Task goal description.\n  \
          - Targets: `crates/cli/src/commands/pipeline_driver.rs`\n  \
          - **Files**: `crates/cli/src/commands/pipeline_driver.rs`\n  \
          - Change: Implement attempt reconciliation.\n  \
          - Acceptance: Deterministic transitions.\n\n\
        ## Test Plan\n\n\
        | ID | Type | Description | Covers |\n\
        | --- | --- | --- | --- |\n\
        | {probe_id} | integration | Continuity probe | {task_id} |\n\n\
        ## Status\n\n\
        Workflow: IMPLEMENT\n"
    );
    fs::write(&prompt, &prompt_content).unwrap();

    let state_md = repo.path().join(".dev/state.md");
    fs::write(
        &state_md,
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let prompt_hash = hash(&fs::read(&prompt).unwrap());
    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();

    // Fixed process-identity fixture
    let fixed_attempt_id = "attempt-t38-fixed-fixture";
    let fixed_pid: u32 = 4242;
    let fixed_birth = "2026-09-29T10:00:00Z".to_string();

    // 1. Pure coordinator transition verification with fixed process-identity fixture
    // Tests: delayed (Live wait), conflict (Unknown on mismatch), restart (reloaded active attempt prevents duplicate dispatch, then finishes)
    {
        let mut pure_coord =
            CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
        bind_fixture(&mut pure_coord, &std::env::current_dir().unwrap());
        pure_coord
            .activate_codex_stop_v1("fixed-activation-token".into())
            .unwrap();
        pure_coord.claim_attempt(fixed_attempt_id.into()).unwrap();
        pure_coord
            .bind_process(fixed_pid, Some(fixed_birth.clone()))
            .unwrap();

        let conflict_birth_obs = OwnerObservation {
            verdict: AttemptOwnership::Live,
            observed_pid: Some(fixed_pid),
            observed_birth: Some("mismatched-birth-token".into()),
        };
        let verdict = pure_coord.recover_owner(conflict_birth_obs).unwrap();
        assert_eq!(verdict, AttemptOwnership::Unknown);
        assert_eq!(
            pure_coord.next_action,
            NextAction::Blocked {
                reason: "attempt-owner-unknown".into()
            }
        );

        let mut live_coord =
            CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
        bind_fixture(&mut live_coord, &std::env::current_dir().unwrap());
        live_coord
            .activate_codex_stop_v1("fixed-activation-token".into())
            .unwrap();
        live_coord.claim_attempt(fixed_attempt_id.into()).unwrap();
        live_coord
            .bind_process(fixed_pid, Some(fixed_birth.clone()))
            .unwrap();

        let live_obs = OwnerObservation {
            verdict: AttemptOwnership::Live,
            observed_pid: Some(fixed_pid),
            observed_birth: Some(fixed_birth.clone()),
        };
        let verdict = live_coord.recover_owner(live_obs).unwrap();
        assert_eq!(verdict, AttemptOwnership::Live);
        assert_eq!(
            live_coord.next_action,
            NextAction::ResumeTask {
                task_id: task_id.clone(),
                phase: "implement".into(),
            }
        );

        let err = live_coord
            .claim_attempt("attempt-t38-second".into())
            .unwrap_err();
        assert_eq!(
            err,
            pipeline::coordinator::CoordinatorError::DispatchAlreadyClaimed
        );
    }

    // 2. CLI Unknown-owner path (conflict transition: recorded pid with no terminal log)
    // Setup initial coordinator state and extra files to verify zero mutations
    let coordinator_path = root.join("coordinator.json");
    let cursor_path = root.join("task-cursor.json");
    let progress_path = root.join("progress.json");
    let mock_attempt_path = root.join("mock-attempt.txt");

    fs::write(
        &cursor_path,
        format!("{{\"current_task\":\"{}\"}}", task(1)),
    )
    .unwrap();
    fs::write(&progress_path, b"{\"status\":\"pending\"}").unwrap();
    fs::write(&mock_attempt_path, b"mock-attempt-content").unwrap();

    let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, &root);
    state.revision = 1;
    state.claim_attempt(fixed_attempt_id.into()).unwrap();
    state
        .bind_process(fixed_pid, Some(fixed_birth.clone()))
        .unwrap();
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    // The owner of the recorded pid is gone and no terminal log exists. On
    // Windows the held custody proves that the executor stopped, so Entry
    // backfills the attempt. Elsewhere it records it and keeps the refusal.
    let files_before_unknown = walkdir(&root);
    let out = run(repo.path(), &prompt, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let backfill = resend_records(
        &root
            .join(&task_id)
            .join("executor-redispatch/implement/attempt-1"),
    );
    assert_eq!(backfill.len(), 1, "stderr: {stderr}");
    assert_eq!(backfill[0].1["terminal_state"], "owner-dead");
    if cfg!(target_os = "windows") {
        assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("action=backfilled"));
        let closed: CoordinatorState =
            serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
        assert!(closed.active_attempt.is_none());
    } else {
        assert_ne!(
            out.status.code(),
            Some(0),
            "unknown-owner path must fail closed without kill or reclaim"
        );
        assert!(
            stderr.contains("attempt-owner-unknown"),
            "stderr must contain attempt-owner-unknown: {stderr}"
        );
        // `walkdir` reports file names only, so the redispatch record files are
        // removed by listing their directory.
        let mut files_after_unknown = walkdir(&root);
        for redispatched in walkdir(&root.join(&task_id).join("executor-redispatch")) {
            let position = files_after_unknown
                .iter()
                .position(|file| *file == redispatched)
                .unwrap();
            files_after_unknown.remove(position);
        }
        assert_eq!(
            files_before_unknown, files_after_unknown,
            "cursor, attempt, progress and coordinator files must be unchanged on unknown-owner path"
        );
    }

    let attempt_logs_unknown: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .collect();
    assert_eq!(
        attempt_logs_unknown.len(),
        0,
        "provider-start count must be zero on unknown-owner path"
    );

    let mut state_no_pid =
        CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
    state_no_pid.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state_no_pid, &root);
    state_no_pid.revision = 1;
    state_no_pid.claim_attempt(fixed_attempt_id.into()).unwrap();
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state_no_pid).unwrap(),
    )
    .unwrap();

    let files_before_no_pid = walkdir(&root);
    let out_no_pid = run(repo.path(), &prompt, &[]);
    assert_ne!(out_no_pid.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out_no_pid.stderr)
        .contains("attempt-owner-unknown: refusing kill, reclaim, or redispatch"));
    let files_after_no_pid = walkdir(&root);
    assert_eq!(
        files_before_no_pid, files_after_no_pid,
        "files must remain unchanged when attempt has no PID"
    );

    // 3. CLI Attach transition (dead attempt with terminal log)
    // Add an unreadable non-UTF-8 binary file to ensure find_terminal_attempt_log skips it cleanly
    let binary_unreadable_path = root.join("corrupt-attempt.bin");
    fs::write(&binary_unreadable_path, [0xFF, 0xFE, 0xFD, 0x80]).unwrap();

    state.revision = 2;
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let terminal_log_path = root.join(format!("{fixed_attempt_id}.log"));
    let terminal_log_content = format!(
        "attempt_id:       {fixed_attempt_id}\n\
        task_id:          {task_id}\n\
        phase:            implement\n\
        terminal_state:   completed\n"
    );
    fs::write(&terminal_log_path, terminal_log_content.as_bytes()).unwrap();

    let out_attach = run(repo.path(), &prompt, &[]);
    assert_eq!(
        out_attach.status.code(),
        Some(0),
        "attach transition must succeed: stderr={}",
        String::from_utf8_lossy(&out_attach.stderr)
    );
    let attach_stdout = String::from_utf8_lossy(&out_attach.stdout);
    assert!(
        attach_stdout.contains(&format!(
            "attempt={fixed_attempt_id} ownership=dead action=attached log="
        )),
        "stdout must indicate attached action: {attach_stdout}"
    );

    let attached_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert!(
        attached_state.active_attempt.is_none(),
        "active_attempt must be cleared after attach transition"
    );
    assert!(
        attached_state
            .last_verified_evidence
            .as_ref()
            .is_some_and(|e| e.starts_with("attempt-log:")),
        "last_verified_evidence must record the terminal attempt log"
    );
    assert!(
        attached_state.revision > state.revision,
        "revision must be incremented atomically"
    );

    let attempt_logs_attach: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.ends_with(".log") && name != format!("{fixed_attempt_id}.log")
        })
        .collect();
    assert_eq!(
        attempt_logs_attach.len(),
        0,
        "provider-start count must be zero on attach path"
    );

    // 4. Restart transition: re-entering after attach
    // Coordinator now has active_attempt = None; running status reports clean state without restarting provider
    let out_status = run(repo.path(), &prompt, &["--status"]);
    assert_eq!(out_status.status.code(), Some(0));
    let status_str = String::from_utf8_lossy(&out_status.stdout);
    assert!(status_str.contains("profile=CodexStopV1"));

    // 5. Delayed (Live wait) CLI transition if on Linux or platform where process_birth_identity returns an identity
    if let Some(live_birth) = dispatch::dispatch::process_birth_identity(std::process::id()) {
        let mut live_cli_state =
            CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
        live_cli_state.profile = ContinuationProfile::CodexStopV1;
        bind_fixture(&mut live_cli_state, &root);
        live_cli_state.revision = 10;
        live_cli_state
            .claim_attempt("attempt-t38-live".into())
            .unwrap();
        live_cli_state
            .bind_process(std::process::id(), Some(live_birth))
            .unwrap();
        let revision_before_recovery = live_cli_state.revision;
        fs::write(
            &coordinator_path,
            serde_json::to_vec_pretty(&live_cli_state).unwrap(),
        )
        .unwrap();

        let live_out = run(repo.path(), &prompt, &[]);
        assert_eq!(
            live_out.status.code(),
            Some(0),
            "live wait transition must exit 0: stderr={}",
            String::from_utf8_lossy(&live_out.stderr)
        );
        let live_stdout = String::from_utf8_lossy(&live_out.stdout);
        assert!(
            live_stdout.contains("ownership=live action=wait"),
            "stdout must indicate live wait action: {live_stdout}"
        );
        let live_saved: CoordinatorState =
            serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
        assert_eq!(
            live_saved.revision,
            revision_before_recovery + 1,
            "live recovery must advance the revision once"
        );
    }
}

fn ensure_fixture_executor() -> &'static Path {
    static FIXTURE_DIR: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    FIXTURE_DIR
        .get_or_init(|| {
            let tmp = TempDir::new().expect("create fixture temp dir");
            let src_path = tmp.path().join("mock_executor.rs");
            let src = r####"
use std::io::Read;
fn fixture_task_id(input: &str) -> String {
    input
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '-')
        .find(|part| {
            part.strip_prefix("T-").is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .unwrap_or_default()
        .to_string()
}
fn main() {
    // Script mode: MOCK_SCRIPT names a file whose lines give the action of each
    // call. The call count lives in mock-calls.count next to the script, and the
    // last line repeats once the script runs out.
    let mut scripted_receipt: Option<String> = None;
    let mut fail_after_receipt = false;
    if let Ok(script) = std::env::var("MOCK_SCRIPT") {
        let script = std::path::PathBuf::from(script);
        let dir = script.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let counter = dir.join("mock-calls.count");
        let calls = std::fs::read_to_string(&counter)
            .ok()
            .and_then(|text| text.trim().parse::<usize>().ok())
            .unwrap_or(0)
            + 1;
        let _ = std::fs::write(&counter, calls.to_string());
        let lines: Vec<String> = std::fs::read_to_string(&script)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let action = lines
            .get(calls - 1)
            .or(lines.last())
            .cloned()
            .unwrap_or_else(|| "pass".to_owned());
        if action == "exit" {
            std::process::exit(1);
        }
        fail_after_receipt = action.starts_with("fail-after:");
        let file = action
            .strip_prefix("receipt:")
            .or_else(|| action.strip_prefix("fail-after:"));
        if let Some(file) = file {
            scripted_receipt = std::fs::read(dir.join(file))
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    if std::env::var("MOCK_EXIT_FAILURE").is_ok() {
        std::process::exit(1);
    }
    let mut stdin_content = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_content);
    let task = fixture_task_id(&stdin_content);
    let mut review_phase = false;
    for line in stdin_content.lines() {
        if let Some(pos) = line.find("receipt file: ") {
            let mut path = line[pos + "receipt file: ".len()..].trim();
            if path.ends_with('.') {
                path = &path[..path.len() - 1];
            }
            if !path.is_empty() {
                if let Some(parent) = std::path::Path::new(path).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                review_phase |= path.contains("-test.receipt.md") || path.contains("-audit.receipt.md");
                let scripted = scripted_receipt.clone().filter(|_| {
                    path.contains("-test.receipt.md") || path.contains("-audit.receipt.md")
                });
                let mut content = if let Some(c) = scripted {
                    c
                } else if path.contains("-test.receipt.md") {
                    if let Ok(c) = std::env::var("MOCK_TEST_RECEIPT") {
                        c
                    } else {
                        format!("### [{task}] 2026-09-29\nVerdict: PASS\nFailed: 0\nRed-proof base failure: expected failure observed\nEvidence: test passed\n")
                    }
                } else if path.contains("-audit.receipt.md") {
                    if let Ok(c) = std::env::var("MOCK_AUDIT_RECEIPT") {
                        c
                    } else {
                        format!("### [{task}] 2026-09-29\nVerdict: APPROVE\n<!-- AUDIT_REVIEW: CLEAR -->\nEvidence: no blocking issues; audit passed\n")
                    }
                } else {
                    format!("### [{task}] 2026-09-29\noverall: pass\n")
                };
                if !content.contains("Pipeline Evidence:")
                    && (path.contains("-test.receipt.md") || path.contains("-audit.receipt.md"))
                {
                    let task = fixture_task_id(&stdin_content);
                    let producer = if path.contains("-test.receipt.md") { "TESTER" } else { "AUDITOR" };
                    let safety_failed = content.to_ascii_lowercase().contains("protected path");
                    let security_gate = if safety_failed { "fail" } else { "pass" };
                    let gate_outcome = if safety_failed { "fail" } else { "pass" };
                    let findings = if safety_failed {
                        "[{\"finding_id\":\"security-001\",\"severity\":\"high\",\"origin\":\"initial\",\"resolution\":\"open\",\"evidence\":[\"plugins/gal-core/conventions/task-quality.md:1\"]}]"
                    } else {
                        "[]"
                    };
                    content.push_str(&format!(
                        "Pipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"fixture-attempt\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"{producer}\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"{security_gate}\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"fixture-gate\",\"premise_id\":\"fixture-premise\",\"premise_text\":\"fixture premise\",\"outcome\":\"{gate_outcome}\",\"findings\":{findings}}}]}}\n",
                        "a".repeat(64), "b".repeat(40)
                    ));
                }
                if path.contains("-audit.receipt.md") {
                    // An AUDIT receipt lists a PASS row for every file the task changed.
                    let prompt_text = stdin_content
                        .lines()
                        .find_map(|line| line.strip_prefix("Source prompt: "))
                        .and_then(|prompt| std::fs::read_to_string(prompt.trim()).ok())
                        .unwrap_or_default();
                    let commit = |label: &str| {
                        prompt_text
                            .lines()
                            .rev()
                            .find_map(|line| line.trim_end().strip_prefix(label))
                            .map(|value| value.trim().to_owned())
                            .filter(|value| value.len() >= 7 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                    };
                    if let (Some(base), Some(last)) = (commit("Task Base Commit:"), commit("Task Final Commit:")) {
                        let listing = std::process::Command::new("git")
                            .args(["diff", "--name-only", "-z", "--no-renames", &base, &last])
                            .output()
                            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                            .unwrap_or_default();
                        content.push_str("\n| File | Verdict | Note |\n| --- | --- | --- |\n");
                        for file in listing.split('\0').filter(|name| !name.is_empty()) {
                            content.push_str(&format!("| {file} | PASS | fixture |\n"));
                        }
                    }
                }
                let _ = std::fs::write(path, content);
            }
        }
    }
    if let Ok(receipt_path) = std::env::var("MOCK_RECEIPT_PATH") {
        if let Some(parent) = std::path::Path::new(&receipt_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&receipt_path, format!("### [{task}] 2026-09-29\noverall: pass\n"));
    }
    if let Ok(touch_path) = std::env::var("MOCK_TOUCH_FILE") {
        if let Some(parent) = std::path::Path::new(&touch_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&touch_path, b"unauthorized change");
    }
    // TEST and AUDIT must leave the assigned workdir unchanged.
    if std::env::var("MOCK_UNRELATED_CHANGE").is_ok() {
        let _ = std::fs::write("mock-unrelated.txt", b"unrelated change\n");
    } else if !review_phase {
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("crates/pipeline/src/task_spec.rs")
            .and_then(|mut f| std::io::Write::write_all(&mut f, b"// implement writeback\n"));
    }
    if fail_after_receipt {
        std::process::exit(1);
    }
    println!("{{\"conversation_id\":\"176f1141-b606-47aa-a47b-76f2a6147623\",\"status\":\"SUCCESS\"}}");
}
"####;
            std::fs::write(&src_path, src).expect("write mock executor source");
            #[cfg(target_os = "windows")]
            let exe_name = "agy.exe";
            #[cfg(not(target_os = "windows"))]
            let exe_name = "agy";
            let primary_exe = tmp.path().join(exe_name);
            let status = Command::new("rustc")
                .arg(&src_path)
                .arg("-o")
                .arg(&primary_exe)
                .status()
                .expect("compile mock executor with rustc");
            assert!(status.success(), "rustc compilation must succeed");
            tmp
        })
        .path()
}

fn run_with_env(
    root: &Path,
    prompt: &Path,
    extra: &[&str],
    envs: &[(&str, &std::ffi::OsStr)],
) -> std::process::Output {
    let mut cmd = common::gal_command!("pipeline");
    cmd.current_dir(root)
        .args(["--require-codex-stop-v1", prompt.to_str().unwrap()])
        .args(extra);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn guarded_implement_segment_drives_in_process_dispatch_and_boundary_check() {
    let task_id = task(1);
    let prompt_hash = "mock-prompt-hash".to_string();
    let mut pure_coord =
        CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
    bind_fixture(&mut pure_coord, &std::env::current_dir().unwrap());
    pure_coord.activate_codex_stop_v1("token".into()).unwrap();
    assert_eq!(pure_coord.revision, 2);

    assert_eq!(
        pure_coord.bind_process(1234, None).unwrap_err(),
        pipeline::coordinator::CoordinatorError::AttemptMissing
    );
    assert_eq!(
        pure_coord.finish_attempt("attempt-1", None).unwrap_err(),
        pipeline::coordinator::CoordinatorError::AttemptMissing
    );

    let rev_claim = pure_coord.claim_attempt("attempt-1".into()).unwrap();
    assert_eq!(rev_claim, 3);
    assert_eq!(pure_coord.revision, 3);
    assert!(pure_coord
        .active_attempt
        .as_ref()
        .is_some_and(|a| a.dispatch_claimed));

    assert_eq!(
        pure_coord.claim_attempt("attempt-2".into()).unwrap_err(),
        pipeline::coordinator::CoordinatorError::DispatchAlreadyClaimed
    );

    let rev_bind = pure_coord
        .bind_process(1234, Some("birth-token".into()))
        .unwrap();
    assert_eq!(rev_bind, 4);
    assert_eq!(pure_coord.revision, 4);
    assert_eq!(
        pure_coord.active_attempt.as_ref().unwrap().process_id,
        Some(1234)
    );

    assert_eq!(
        pure_coord
            .finish_attempt("wrong-attempt", None)
            .unwrap_err(),
        pipeline::coordinator::CoordinatorError::InvalidTransition("attempt identity mismatch")
    );
    let rev_finish = pure_coord
        .finish_attempt(
            "attempt-1",
            Some("implement-dispatch:Success;boundary:pass".into()),
        )
        .unwrap();
    assert_eq!(rev_finish, 5);
    assert_eq!(pure_coord.revision, 5);
    assert!(pure_coord.active_attempt.is_none());
    assert_eq!(
        pure_coord.last_verified_evidence.as_deref(),
        Some("implement-dispatch:Success;boundary:pass")
    );

    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());

    fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();

    let conv_dir = repo.path().join("plugins/gal-core/conventions");
    fs::create_dir_all(&conv_dir).unwrap();
    fs::write(
        conv_dir.join("task-quality.md"),
        "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
    )
    .unwrap();

    let agents_dir = repo.path().join("plugins/gal-core/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(
        agents_dir.join("golem-implementer.agent.md"),
        "---\nname: golem-implementer\n---\n",
    )
    .unwrap();

    let target_dir = repo.path().join("crates/pipeline/src");
    fs::create_dir_all(&target_dir).unwrap();
    let target_file = target_dir.join("task_spec.rs");
    fs::write(&target_file, b"// original content\n").unwrap();

    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let probe_id = task_id.replacen('T', "TP", 1);
    let prompt_content = format!(
        "# Plan Prompt: Continuity\n\n\
        ## Files to Create or Modify\n\n\
        - `crates/pipeline/src/task_spec.rs`\n\n\
        ## Tasks\n\n\
        - [ ] {task_id} — Task goal description.\n  \
          - Targets: `crates/pipeline/src/task_spec.rs`\n  \
          - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
          - Change: Implement guarded implement segment.\n  \
          - Acceptance: Verifies all transitions.\n\n\
        ## Test Plan\n\n\
        | ID | Type | Description | Covers |\n\
        | --- | --- | --- | --- |\n\
        | {probe_id} | integration | Continuity probe | {task_id} |\n\n\
        ## Status\n\n\
        Workflow: IMPLEMENT\n"
    );
    let prompt_content = add_verification_contract(prompt_content, &task_id);
    fs::write(&prompt, &prompt_content).unwrap();

    let state_md = repo.path().join(".dev/state.md");
    fs::write(
        &state_md,
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());

    // Fixture executor and mock routing home
    let fixture_dir = ensure_fixture_executor();
    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    let routing_json = r#"{
        "executorRouting": {
            "executors": { "agy": "gemini-2.5-pro" },
            "pipeline": {
                "CODER": { "executor": "agy" }
            }
        }
    }"#;
    fs::write(cfg_dir.join("config.json"), routing_json).unwrap();

    let mut paths = vec![fixture_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();

    let home_str = user_home.path().as_os_str();
    let key_str = std::ffi::OsStr::new("mock-gemini-key");

    let base_envs: [(&str, &std::ffi::OsStr); 4] = [
        ("USERPROFILE", home_str),
        ("HOME", home_str),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", key_str),
    ];

    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let coordinator_path = root.join("coordinator.json");
    let prompt_hash = hash(&fs::read(&prompt).unwrap());

    let task_log_dir = root.join(&task_id);
    let count_attempt_logs = || -> usize {
        if !task_log_dir.exists() {
            return 0;
        }
        fs::read_dir(&task_log_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .count()
    };

    let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "implement");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, &root);
    state.revision = 1;
    state
        .claim_attempt("active-existing-attempt".into())
        .unwrap();
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    assert_eq!(count_attempt_logs(), 0);

    let out_blocked = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "implement"],
        &base_envs,
    );
    assert_ne!(out_blocked.status.code(), Some(0));
    let blocked_err = String::from_utf8_lossy(&out_blocked.stderr);
    assert!(
        blocked_err.contains("active attempt exists; refusing provider start"),
        "stderr: {blocked_err}"
    );
    assert_eq!(
        count_attempt_logs(),
        0,
        "zero provider starts while active attempt exists"
    );

    state.active_attempt = None;
    state.revision = 1;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "implement".into(),
    };
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let out_pass = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "implement"],
        &base_envs,
    );
    assert_eq!(
        out_pass.status.code(),
        Some(0),
        "passing implement segment must succeed: stderr={}",
        String::from_utf8_lossy(&out_pass.stderr)
    );

    assert_eq!(
        count_attempt_logs(),
        1,
        "exactly one provider start for implement segment"
    );

    let log_file = fs::read_dir(&task_log_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .unwrap();
    let log_content = fs::read_to_string(log_file.path()).unwrap();
    assert!(
        log_content.contains("terminal_state:  completed"),
        "executor log must show completed: {log_content}"
    );
    assert!(
        log_content.contains("phase:           implement"),
        "executor log must show phase implement: {log_content}"
    );

    let passed_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        passed_state.phase, "test",
        "passing boundary check must advance phase to test"
    );
    assert_eq!(
        passed_state.next_action,
        NextAction::StartTask {
            task_id: task_id.clone(),
            phase: "test".into(),
        },
        "next action must be start test task"
    );
    assert!(
        passed_state.active_attempt.is_none(),
        "active attempt must be cleared after finish"
    );
    assert!(
        passed_state
            .last_verified_evidence
            .as_ref()
            .is_some_and(|e| e.contains("boundary:pass")),
        "last_verified_evidence must record boundary:pass: {:?}",
        passed_state.last_verified_evidence
    );
    assert_eq!(passed_state.revision, 5);

    let unauthorized_path = repo.path().join("crates/pipeline/src/outside_target.txt");
    let touch_str = unauthorized_path.as_os_str();
    let mut fail_envs = base_envs.to_vec();
    fail_envs.push(("MOCK_TOUCH_FILE", touch_str));

    let prompt_before = fs::read_to_string(&prompt).unwrap();

    state.phase = "implement".into();
    state.revision = 10;
    state.active_attempt = None;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "implement".into(),
    };
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let logs_before_fail = count_attempt_logs();

    let out_fail = run_with_env(
        repo.path(),
        &prompt,
        &["--resume", "--task", &task_id, "--phase", "implement"],
        &fail_envs,
    );
    assert_eq!(
        out_fail.status.code(),
        Some(0),
        "failing boundary check stops at checkpoint and exits 0: stderr={}",
        String::from_utf8_lossy(&out_fail.stderr)
    );

    assert_eq!(count_attempt_logs(), logs_before_fail + 1);

    let failed_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        failed_state.phase, "implement",
        "phase remains implement on boundary failure"
    );
    assert!(failed_state.active_attempt.is_none());
    assert!(
        matches!(
            failed_state.checkpoint.as_ref().map(|c| c.kind),
            Some(CheckpointKind::BoundaryWidening)
        ),
        "checkpoint kind must be BoundaryWidening: {:?}",
        failed_state.checkpoint
    );
    let head_out = Command::new("git")
        .current_dir(repo.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    assert_eq!(
        failed_state
            .checkpoint
            .as_ref()
            .and_then(|c| c.commit.clone()),
        Some(head),
        "BoundaryWidening checkpoint must bind to current HEAD"
    );
    let chk_id = failed_state
        .checkpoint
        .as_ref()
        .unwrap()
        .checkpoint_id
        .clone();
    assert_eq!(
        failed_state.next_action,
        NextAction::AwaitOrchestrator {
            checkpoint_id: chk_id
        }
    );
    assert!(
        failed_state
            .last_verified_evidence
            .as_ref()
            .is_some_and(|e| e.contains("boundary:fail")),
        "last_verified_evidence must record boundary:fail: {:?}",
        failed_state.last_verified_evidence
    );
    assert_boundary_refused(
        coordinator_path.parent().unwrap(),
        "crates/pipeline/src/outside_target.txt",
    );

    // Verify driver never widened Targets itself
    let prompt_after = fs::read_to_string(&prompt).unwrap();
    assert_eq!(
        prompt_before, prompt_after,
        "driver must never change Targets or prompt on boundary widening failure"
    );
}

// The guarded test and audit segments share one fixture. Each test starts from a coordinator state
// that names the scenario and runs only the launches that it needs.
struct GuardedFixture {
    repo: TempDir,
    prompt: PathBuf,
    user_home: TempDir,
    path: std::ffi::OsString,
    coordinator_path: PathBuf,
    task_id: String,
    state: CoordinatorState,
}

impl GuardedFixture {
    fn new() -> Self {
        let task_id = task(1);
        let repo = TempDir::new().unwrap();
        init_git_repo(repo.path());
        write_empty_cargo_package(repo.path());

        fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();

        let conv_dir = repo.path().join("plugins/gal-core/conventions");
        fs::create_dir_all(&conv_dir).unwrap();
        fs::write(
            conv_dir.join("task-quality.md"),
            "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
        )
        .unwrap();

        let agents_dir = repo.path().join("plugins/gal-core/agents");
        fs::create_dir_all(&agents_dir).unwrap();
        for role in ["implementer", "tester", "auditor"] {
            fs::write(
                agents_dir.join(format!("golem-{role}.agent.md")),
                format!("---\nname: golem-{role}\n---\n"),
            )
            .unwrap();
        }

        let target_dir = repo.path().join("crates/pipeline/src");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("task_spec.rs"), b"// original content\n").unwrap();

        let state_md = repo.path().join(".dev/state.md");
        fs::create_dir_all(state_md.parent().unwrap()).unwrap();
        fs::write(
            &state_md,
            "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
        )
        .unwrap();

        assert!(Command::new("git")
            .current_dir(repo.path())
            .args(["add", "."])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(repo.path())
            .args(["commit", "-q", "-m", "init"])
            .status()
            .unwrap()
            .success());

        let head_out = Command::new("git")
            .current_dir(repo.path())
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(head_out.status.success());
        let base = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
        let head = commit_owned_package_change(repo.path());

        let prompt_dir = repo.path().join(".dev/plans");
        fs::create_dir_all(&prompt_dir).unwrap();
        let prompt = prompt_dir.join("continuity.prompt.md");
        let probe_id = task_id.replacen('T', "TP", 1);
        let prompt_content = format!(
            "# Plan Prompt: Continuity\n\n\
            ## Files to Create or Modify\n\n\
            - `crates/pipeline/src/task_spec.rs`\n\n\
            ## Tasks\n\n\
            - [ ] {task_id} — Task goal description.\n  \
              - Targets: `crates/pipeline/src/task_spec.rs`\n  \
              - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
              - Change: Implement test and audit segments.\n  \
              - Acceptance: Verifies all transitions.\n\n\
            ## Status\n\n\
            Workflow: IMPLEMENT\n\
            Task Base Commit: {base}\n\
            Task Final Commit: {head}\n\n\
            ## Test Results\n\n\
            ## Review Results\n\n\
            ## Test Plan\n\n\
            | ID | Type | Description | Covers |\n\
            | --- | --- | --- | --- |\n\
            | {probe_id} | integration | Continuity probe | {task_id} |\n"
        );
        let prompt_content = add_verification_contract(prompt_content, &task_id);
        fs::write(&prompt, &prompt_content).unwrap();

        // Fixture executor and mock routing home
        let fixture_dir = ensure_fixture_executor();
        let user_home = TempDir::new().unwrap();
        let cfg_dir = user_home.path().join(".gal/config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let routing_json = r#"{
            "executorRouting": {
                "executors": { "agy": "gemini-2.5-pro" },
                "pipeline": {
                    "TESTER": { "executor": "agy" },
                    "AUDITOR": { "executor": "agy" },
                    "CODER": { "executor": "agy" }
                }
            }
        }"#;
        fs::write(cfg_dir.join("config.json"), routing_json).unwrap();

        let mut paths = vec![fixture_dir.to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let path = std::env::join_paths(paths).unwrap();

        let root = repo.path().join(".dev/pipeline/continuity");
        fs::create_dir_all(&root).unwrap();
        let coordinator_path = root.join("coordinator.json");
        let prompt_hash = hash(&fs::read(&prompt).unwrap());

        let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "test");
        state.profile = ContinuationProfile::CodexStopV1;
        bind_fixture(&mut state, &root);
        state.revision = 1;
        state.next_action = NextAction::ResumeTask {
            task_id: task_id.clone(),
            phase: "test".into(),
        };
        fs::write(
            &coordinator_path,
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
        Self {
            repo,
            prompt,
            user_home,
            path,
            coordinator_path,
            task_id,
            state,
        }
    }

    // Reset the coordinator to the test phase with the given revision and retry attempt.
    fn restart_test(&mut self, revision: u64, attempt: u32) {
        self.state.phase = "test".into();
        self.state.revision = revision;
        self.state.retry.attempt = attempt;
        self.state.retry.max_attempts = 3;
        self.state.active_attempt = None;
        self.state.next_action = NextAction::ResumeTask {
            task_id: self.task_id.clone(),
            phase: "test".into(),
        };
        fs::write(
            &self.coordinator_path,
            serde_json::to_vec_pretty(&self.state).unwrap(),
        )
        .unwrap();
    }

    fn resume(&self, extra: &[(&str, &std::ffi::OsStr)]) -> std::process::Output {
        let mut envs: Vec<(&str, &std::ffi::OsStr)> = vec![
            ("USERPROFILE", self.user_home.path().as_os_str()),
            ("HOME", self.user_home.path().as_os_str()),
            ("PATH", &self.path),
            ("GEMINI_API_KEY", std::ffi::OsStr::new("mock-gemini-key")),
        ];
        envs.extend_from_slice(extra);
        run_with_env(
            self.repo.path(),
            &self.prompt,
            &["--resume", "--task", &self.task_id, "--phase", "test"],
            &envs,
        )
    }

    fn count_attempt_logs(&self) -> usize {
        let dir = self
            .repo
            .path()
            .join(".dev/pipeline/continuity")
            .join(&self.task_id);
        if !dir.exists() {
            return 0;
        }
        fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .count()
    }

    fn logs(&self) -> Vec<String> {
        let dir = self
            .repo
            .path()
            .join(".dev/pipeline/continuity")
            .join(&self.task_id);
        fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .map(|e| fs::read_to_string(e.path()).unwrap())
            .collect()
    }

    fn read_state(&self) -> CoordinatorState {
        serde_json::from_slice(&fs::read(&self.coordinator_path).unwrap()).unwrap()
    }

    // The phase records of the run, one per provider launch.
    fn phase_records(&self) -> Vec<pipeline::report::EvidenceRecord> {
        let store = pipeline::report::EvidenceStore::open(&self.repo.path().join(".git")).unwrap();
        let mut phases = Vec::new();
        for run in fs::read_dir(self.repo.path().join(".git/gal/evidence/v1")).unwrap() {
            let run = run.unwrap();
            if !run.file_type().unwrap().is_dir() {
                continue;
            }
            let run = run.file_name().to_string_lossy().into_owned();
            for entry in store.list_page(&run, None, 256).unwrap().entries {
                let record = store.read(&run, &entry.record_id).unwrap();
                if record.source_kind == "phase" {
                    phases.push(record);
                }
            }
        }
        phases
    }
}

#[test]
fn guarded_happy_path_runs_test_then_audit_and_converges() {
    let fixture = GuardedFixture::new();
    let out_happy = fixture.resume(&[]);
    assert_eq!(
        out_happy.status.code(),
        Some(0),
        "happy path test + audit must succeed: stderr={}",
        String::from_utf8_lossy(&out_happy.stderr)
    );

    assert_eq!(
        fixture.count_attempt_logs(),
        2,
        "test and audit must be separate dispatches (2 starts)"
    );

    let logs = fixture.logs();
    assert!(
        logs.iter().any(
            |l| l.contains("phase:           test") && l.contains("terminal_state:  completed")
        ),
        "test phase log must show completed"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("phase:           audit")
                && l.contains("terminal_state:  completed")),
        "audit phase log must show completed"
    );

    let happy_state = fixture.read_state();
    let completed_prompt = fs::read_to_string(&fixture.prompt).unwrap();
    assert!(
        completed_prompt.contains("\"security_gate\":\"pass\""),
        "the driver must accept and append explicit structured security-pass evidence"
    );
    assert_eq!(
        happy_state.phase, "converge",
        "passing audit sets phase to converge; state={happy_state:?}; prompt={completed_prompt}"
    );
    assert_eq!(
        happy_state.next_action,
        NextAction::StartTask {
            task_id: fixture.task_id.clone(),
            phase: "converge".into(),
        },
        "passing audit sets next action to convergence"
    );
    assert!(
        happy_state
            .last_verified_evidence
            .as_deref()
            .is_some_and(|e| e.contains("audit-verdict:pass")),
        "evidence must record audit-verdict:pass: {:?}",
        happy_state.last_verified_evidence
    );

    let phases = fixture.phase_records();
    assert_eq!(phases.len(), fixture.count_attempt_logs());
    assert!(phases
        .iter()
        .any(|record| record.phase == "test" && record.content["test_verdict"] == "PASS"));
    assert!(phases.iter().any(|record| record.phase == "audit"
        && record.content["pipeline_evidence"]["gates"][0]["findings"] == serde_json::json!([])));
}

#[test]
fn guarded_failing_test_records_one_retry_and_skips_audit() {
    let mut fixture = GuardedFixture::new();
    let task_id = fixture.task_id.clone();
    let test_fail_receipt =
        format!("### [{task_id}] 2026-09-29\n\nVerdict: FAIL\nEvidence: test assertion failed\n");
    fixture.restart_test(10, 0);
    let logs_before = fixture.count_attempt_logs();

    let out_test_fail = fixture.resume(&[(
        "MOCK_TEST_RECEIPT",
        std::ffi::OsStr::new(&test_fail_receipt),
    )]);
    assert_eq!(
        out_test_fail.status.code(),
        Some(0),
        "failing test records retry and exits 0"
    );

    // Only test ran, audit was skipped -> exactly 1 new provider start
    assert_eq!(
        fixture.count_attempt_logs(),
        logs_before + 1,
        "failing test must not run audit (exactly 1 provider start)"
    );

    let test_fail_state = fixture.read_state();
    assert_eq!(
        test_fail_state.retry.attempt, 1,
        "one retry recorded for failing test"
    );
    assert_eq!(
        test_fail_state.next_action,
        NextAction::RetryTask {
            task_id,
            phase: "fix".into(),
            attempt: 1,
        },
        "failing test returns implement fix action"
    );

    let phases = fixture.phase_records();
    assert_eq!(phases.len(), fixture.count_attempt_logs());
    assert!(phases
        .iter()
        .any(|record| record.phase == "test" && record.content["test_verdict"] == "FAIL"));
}

#[test]
fn guarded_blocking_audit_records_a_retry_and_a_fix_action() {
    let mut fixture = GuardedFixture::new();
    let task_id = fixture.task_id.clone();
    let test_pass_receipt =
        format!("### [{task_id}] 2026-09-29\n\nVerdict: PASS\nEvidence: test passed\n");
    let audit_block_receipt = format!(
        "### [{task_id}] 2026-09-29\n\nVerdict: REJECT\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\nEvidence: blocking audit finding\n"
    );
    fixture.restart_test(20, 1);
    let logs_before = fixture.count_attempt_logs();

    let out_audit_block = fixture.resume(&[
        (
            "MOCK_TEST_RECEIPT",
            std::ffi::OsStr::new(&test_pass_receipt),
        ),
        (
            "MOCK_AUDIT_RECEIPT",
            std::ffi::OsStr::new(&audit_block_receipt),
        ),
    ]);
    assert_eq!(
        out_audit_block.status.code(),
        Some(0),
        "blocking audit records retry and exits 0"
    );

    assert_eq!(
        fixture.count_attempt_logs(),
        logs_before + 2,
        "test and audit both ran before blocking audit stopped (2 provider starts)"
    );

    let audit_block_state = fixture.read_state();
    assert_eq!(
        audit_block_state.retry.attempt, 2,
        "one retry recorded for blocking audit"
    );
    assert_eq!(
        audit_block_state.next_action,
        NextAction::RetryTask {
            task_id,
            phase: "fix".into(),
            attempt: 2,
        },
        "blocking audit returns implement fix action"
    );

    let phases = fixture.phase_records();
    assert_eq!(phases.len(), fixture.count_attempt_logs());
}

#[test]
fn guarded_protected_path_finding_blocks_at_once_and_keeps_the_high_finding() {
    let mut fixture = GuardedFixture::new();
    let task_id = fixture.task_id.clone();
    let test_pass_receipt =
        format!("### [{task_id}] 2026-09-29\n\nVerdict: PASS\nEvidence: test passed\n");
    let audit_prot_receipt = format!(
        "### [{task_id}] 2026-09-29\n\nVerdict: REJECT\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\nEvidence: Protected Path finding in plugins/gal-core/conventions/\n"
    );
    fixture.restart_test(30, 0);

    let out_audit_prot = fixture.resume(&[
        (
            "MOCK_TEST_RECEIPT",
            std::ffi::OsStr::new(&test_pass_receipt),
        ),
        (
            "MOCK_AUDIT_RECEIPT",
            std::ffi::OsStr::new(&audit_prot_receipt),
        ),
    ]);
    assert_eq!(
        out_audit_prot.status.code(),
        Some(0),
        "protected path finding stops at once and exits 0"
    );

    let audit_prot_state = fixture.read_state();
    assert_eq!(
        audit_prot_state.next_action,
        NextAction::Blocked {
            reason: "security-or-protected-path-finding".into(),
        },
        "Protected Path finding must stop at once with blocked action"
    );
    assert_eq!(
        audit_prot_state.retry.attempt, 0,
        "security/protected-path finding does not consume retry attempt"
    );

    let phases = fixture.phase_records();
    assert_eq!(phases.len(), fixture.count_attempt_logs());
    assert!(phases.iter().any(|record| record.phase == "audit"
        && record.content["pipeline_evidence"]["gates"][0]["findings"][0]["severity"] == "high"));
}

#[test]
fn guarded_retry_ceiling_blocks_and_starts_no_further_provider() {
    let mut fixture = GuardedFixture::new();
    let task_id = fixture.task_id.clone();
    let test_fail_receipt =
        format!("### [{task_id}] 2026-09-29\n\nVerdict: FAIL\nEvidence: test assertion failed\n");
    let test_fail = [(
        "MOCK_TEST_RECEIPT",
        std::ffi::OsStr::new(&test_fail_receipt),
    )];
    fixture.restart_test(40, 2); // Next failure hits max_attempts = 3
    let logs_before = fixture.count_attempt_logs();

    let out_reach_ceiling = fixture.resume(&test_fail);
    assert_eq!(out_reach_ceiling.status.code(), Some(0));
    assert_eq!(fixture.count_attempt_logs(), logs_before + 1);

    let ceiling_state = fixture.read_state();
    assert_eq!(
        ceiling_state.retry.attempt, 3,
        "attempt count reaches ceiling (3)"
    );
    assert_eq!(
        ceiling_state.next_action,
        NextAction::Blocked {
            reason: "retry-limit-exhausted".into(),
        },
        "next action becomes blocked at retry ceiling"
    );

    // Attempting further resume at the ceiling must start zero providers
    let logs_at_ceiling = fixture.count_attempt_logs();
    let out_blocked_ceiling = fixture.resume(&test_fail);
    assert_ne!(
        out_blocked_ceiling.status.code(),
        Some(0),
        "running at retry ceiling must fail closed"
    );
    assert!(
        String::from_utf8_lossy(&out_blocked_ceiling.stderr).contains("retry limit exhausted"),
        "stderr must report retry limit exhausted: {}",
        String::from_utf8_lossy(&out_blocked_ceiling.stderr)
    );
    assert_eq!(
        fixture.count_attempt_logs(),
        logs_at_ceiling,
        "zero further provider starts at retry ceiling"
    );
}

#[test]
fn guarded_receipt_without_a_schema_version_keeps_its_raw_content() {
    let mut fixture = GuardedFixture::new();
    let task_id = fixture.task_id.clone();
    fixture.restart_test(50, 0);
    let old_receipt = format!(
        "### [{task_id}] 2026-09-29\nVerdict: FAIL\nEvidence: old receipt\nPipeline Evidence: {{\"schema_version\":\"unparseable\"}}\n"
    );
    let old_output = fixture.resume(&[("MOCK_TEST_RECEIPT", std::ffi::OsStr::new(&old_receipt))]);
    assert_eq!(
        old_output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&old_output.stderr)
    );

    let phases = fixture.phase_records();
    assert_eq!(phases.len(), fixture.count_attempt_logs());
    let old = phases
        .iter()
        .find(|record| record.source_version == "missing")
        .unwrap();
    assert_eq!(old.content["raw_content"], old_receipt);
    assert!(old.content["missing_fields"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("schema_version")));
    assert_eq!(old.content["criterion_results"], serde_json::json!([]));
}

#[test]
fn empty_criterion_binding_preserves_test_and_audit_spec_digests() {
    use pipeline::task_spec::{
        assemble_plan_task_spec_with_evidence, EvidenceBinding, TaskSpecInput,
    };
    let task = task(1);
    let probe = task.replacen('T', "TP", 1);
    let prompt = format!(
        "## Tasks\n\n- [ ] {task} verify behavior\n  - **Files**: `product.txt`\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | integration | Behavior | {task} |\n"
    );
    for (phase, expected) in [
        (
            "test",
            "6b5a2b150c5b134071f742579266fa346bb696f2697d6b796715722c838788c7",
        ),
        (
            "audit",
            "10de31674af983f1590cb42a784925645629f51f3e128dea6b102bb936051a3f",
        ),
    ] {
        let input = TaskSpecInput {
            task_scope: &task,
            phase,
            prompt_path: ".dev/plans/criterion.prompt.md",
            prompt_body: &prompt,
            generated: "2026-11-12T00:00:00Z",
            git_branch: "main",
            git_head: "0123456789",
            convention_hints: None,
            receipt_path: Some("receipt.md"),
            agent_contract_body: None,
            fix_mode: false,
        };
        let binding = EvidenceBinding::new_with_criteria(
            "attempt".into(),
            "a".repeat(64),
            "b".repeat(40),
            0,
            None,
            Vec::new(),
        );
        let spec = assemble_plan_task_spec_with_evidence(&input, Some(binding)).unwrap();
        assert!(!spec.markdown.contains("criterion_results"));
        assert_eq!(hash(spec.markdown.as_bytes()), expected, "{phase}");
    }
}

#[test]
fn guarded_task_convergence_and_goal_backward_pause() {
    let task_id = task(1);
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());

    fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();

    let conv_dir = repo.path().join("plugins/gal-core/conventions");
    fs::create_dir_all(&conv_dir).unwrap();
    fs::write(
        conv_dir.join("task-quality.md"),
        "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
    )
    .unwrap();

    let agents_dir = repo.path().join("plugins/gal-core/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(
        agents_dir.join("golem-implementer.agent.md"),
        "---\nname: golem-implementer\n---\n",
    )
    .unwrap();
    fs::write(
        agents_dir.join("golem-tester.agent.md"),
        "---\nname: golem-tester\n---\n",
    )
    .unwrap();
    fs::write(
        agents_dir.join("golem-auditor.agent.md"),
        "---\nname: golem-auditor\n---\n",
    )
    .unwrap();

    let target_dir = repo.path().join("crates/pipeline/src");
    fs::create_dir_all(&target_dir).unwrap();
    let target_file = target_dir.join("task_spec.rs");
    fs::write(&target_file, b"// original content\n").unwrap();

    let state_md = repo.path().join(".dev/state.md");
    fs::create_dir_all(state_md.parent().unwrap()).unwrap();
    fs::write(
        &state_md,
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();

    let plan_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&plan_dir).unwrap();
    let source_plan = plan_dir.join("continuity.md");
    fs::write(
        &source_plan,
        format!("# Plan: Continuity\n\n## Tasks\n\n- [ ] {task_id} — Task goal description.\n"),
    )
    .unwrap();

    let prompt = plan_dir.join("continuity.prompt.md");
    let probe_id = task_id.replacen('T', "TP", 1);
    let prompt_content = format!(
        "# Plan Prompt: Continuity\n\n\
        ## Files to Create or Modify\n\n\
        - `crates/pipeline/src/task_spec.rs`\n\n\
        ## Tasks\n\n\
        - [ ] {task_id} — Task goal description.\n  \
          - Targets: `crates/pipeline/src/task_spec.rs`\n  \
          - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
          - Change: Implement convergence.\n  \
          - Acceptance: Verifies all transitions.\n\n\
        ## Status\n\n\
        Workflow: IMPLEMENT\n\
        Current Task: {task_id}\n\
        Task Final Commit: —\n\n\
        ## Test Results\n\n\
        ### [{task_id}]\n\n\
        Verdict: PASS\n\n\
        ## Review Results\n\n\
        ## Test Plan\n\n\
        | ID | Type | Description | Covers |\n\
        | --- | --- | --- | --- |\n\
        | {probe_id} | integration | Continuity probe | {task_id} |\n"
    );
    let prompt_content = add_verification_contract(prompt_content, &task_id);
    fs::write(&prompt, &prompt_content).unwrap();
    common::evidence_fixture_package(repo.path());

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let head_out = Command::new("git")
        .current_dir(repo.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(head_out.status.success());
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let prompt_content = prompt_content.replace(
        "Task Final Commit: —",
        &format!("Task Final Commit: {head}"),
    );
    fs::write(&prompt, &prompt_content).unwrap();
    let engine_task_dir = repo.path().join(".dev/pipeline/continuity").join(&task_id);
    continuity_fixture_engine_record(&engine_task_dir, &prompt);
    let prompt_content = fs::read_to_string(&prompt).unwrap();

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", ".dev/plans/continuity.prompt.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "update task final commit"])
        .status()
        .unwrap()
        .success());

    let fixture_dir = ensure_fixture_executor();
    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    let routing_json = r#"{
        "executorRouting": {
            "executors": { "agy": "gemini-2.5-pro" },
            "pipeline": {
                "TESTER": { "executor": "agy" },
                "AUDITOR": { "executor": "agy" },
                "CODER": { "executor": "agy" }
            }
        }
    }"#;
    fs::write(cfg_dir.join("config.json"), routing_json).unwrap();

    let mut paths = vec![fixture_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();

    let home_str = user_home.path().as_os_str();
    let key_str = std::ffi::OsStr::new("mock-gemini-key");

    let base_envs: [(&str, &std::ffi::OsStr); 4] = [
        ("USERPROFILE", home_str),
        ("HOME", home_str),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", key_str),
    ];

    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let coordinator_path = root.join("coordinator.json");
    let prompt_hash = hash(&fs::read(&prompt).unwrap());

    let task_log_dir = root.join(&task_id);
    let count_attempt_logs = || -> usize {
        if !task_log_dir.exists() {
            return 0;
        }
        fs::read_dir(&task_log_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .count()
    };

    let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "converge");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, &root);
    state.revision = 1;
    state.next_action = NextAction::StartTask {
        task_id: task_id.clone(),
        phase: "converge".into(),
    };
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let prompt_rel = PathBuf::from(".dev/plans/continuity.prompt.md");

    let get_surface_hashes = || -> Vec<(PathBuf, String)> {
        vec![
            (prompt.clone(), hash(&fs::read(&prompt).unwrap())),
            (source_plan.clone(), hash(&fs::read(&source_plan).unwrap())),
            (state_md.clone(), hash(&fs::read(&state_md).unwrap())),
        ]
    };

    // 1. Gate 1 failure: converge_check fails (task is unchecked, cursor not cleared)
    // Verify: stops on first failing gate, Gate 2 does not run, surfaces remain unchanged
    let surfaces_before_gate1_fail = get_surface_hashes();
    let converge_receipt = root.join(format!("{task_id}-converge.receipt.md"));
    let boundary_receipt = root.join(format!("{task_id}-state-boundary.receipt.md"));

    let out_gate1_fail = run_with_env(
        repo.path(),
        &prompt_rel,
        &["--resume", "--task", &task_id, "--phase", "converge"],
        &base_envs,
    );
    assert_ne!(
        out_gate1_fail.status.code(),
        Some(0),
        "converge segment must fail closed when converge_check fails"
    );
    assert!(
        converge_receipt.exists(),
        "converge_check receipt must be written"
    );
    let converge_content = fs::read_to_string(&converge_receipt).unwrap();
    assert!(
        converge_content.contains("overall: fail"),
        "converge_check receipt must show fail: {converge_content}"
    );
    for row in [
        "| three-surface-checkbox | fail |",
        "| cursor-cleared | fail |",
    ] {
        assert!(converge_content.contains(row), "{row}: {converge_content}");
    }
    assert!(
        !boundary_receipt.exists(),
        "boundary_check must not run when converge_check fails (gate order stop on first failure)"
    );

    let surfaces_after_gate1_fail = get_surface_hashes();
    assert_eq!(
        surfaces_before_gate1_fail, surfaces_after_gate1_fail,
        "surfaces must remain unchanged when converge_check fails"
    );
    assert_eq!(
        count_attempt_logs(),
        0,
        "zero provider starts during convergence gate 1 failure"
    );
    assert!(
        !root.join("task-cursor.json").exists(),
        "no unauthorized cursor write on gate 1 failure"
    );
    assert!(
        !root.join("progress.json").exists(),
        "no unauthorized progress write on gate 1 failure"
    );

    // 2. Gate 2 failure: converge_check passes, boundary_check --boundary-kind state-recording fails
    // Update prompt and source plan so converge_check bookkeeping checks pass
    let prompt_checked = prompt_content
        .replace(
            &format!("- [ ] {task_id} — Task goal description."),
            &format!("- [x] {task_id} — Task goal description. *({head})*"),
        )
        .replace(&format!("Current Task: {task_id}"), "Current Task: —");
    fs::write(&prompt, &prompt_checked).unwrap();

    let source_checked = format!(
        "# Plan: Continuity\n\n## Tasks\n\n- [x] {task_id} — Task goal description. *({head})*\n"
    );
    fs::write(&source_plan, &source_checked).unwrap();

    // Commit changes to git so head matches
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", ".dev/plans/"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "check task and clear cursor"])
        .status()
        .unwrap()
        .success());

    let new_head_out = Command::new("git")
        .current_dir(repo.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let new_head = String::from_utf8_lossy(&new_head_out.stdout)
        .trim()
        .to_string();

    let prompt_checked = prompt_checked.replace(&head, &new_head);
    fs::write(&prompt, &prompt_checked).unwrap();
    let source_checked = source_checked.replace(&head, &new_head);
    fs::write(&source_plan, &source_checked).unwrap();

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-a", "-m", "update commit note"])
        .status()
        .unwrap()
        .success());

    let outside_file = repo.path().join("crates/pipeline/src/outside.txt");
    fs::write(
        &outside_file,
        b"unauthorized change outside state-recording boundary",
    )
    .unwrap();

    let surfaces_before_gate2_fail = get_surface_hashes();

    let updated_prompt_hash = hash(&fs::read(&prompt).unwrap());
    state.prompt_sha256 = updated_prompt_hash.clone();
    state.revision = 10;
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let out_gate2_fail = run_with_env(
        repo.path(),
        &prompt_rel,
        &["--resume", "--task", &task_id, "--phase", "converge"],
        &base_envs,
    );
    assert_ne!(
        out_gate2_fail.status.code(),
        Some(0),
        "converge segment must fail closed when boundary_check fails"
    );
    assert!(
        converge_receipt.exists(),
        "converge_check receipt must exist"
    );
    let converge_pass_content = fs::read_to_string(&converge_receipt).unwrap();
    assert!(
        converge_pass_content.contains("overall: pass"),
        "converge_check must pass: {converge_pass_content}"
    );
    assert!(
        boundary_receipt.exists(),
        "boundary_check receipt must exist (ran second)"
    );
    let boundary_fail_content = fs::read_to_string(&boundary_receipt).unwrap();
    assert!(
        boundary_fail_content.contains("overall: fail"),
        "boundary_check must fail due to outside file: {boundary_fail_content}"
    );
    assert!(
        boundary_fail_content.contains("out-of-allowlist (state-recording)")
            && boundary_fail_content.contains("crates/pipeline/src/outside.txt"),
        "{boundary_fail_content}"
    );

    let surfaces_after_gate2_fail = get_surface_hashes();
    assert_eq!(
        surfaces_before_gate2_fail, surfaces_after_gate2_fail,
        "surfaces must remain unchanged when boundary_check fails"
    );
    assert_eq!(
        count_attempt_logs(),
        0,
        "zero provider starts during convergence gate 2 failure"
    );
    assert!(
        !root.join("task-cursor.json").exists(),
        "no unauthorized cursor write on gate 2 failure"
    );
    assert!(
        !root.join("progress.json").exists(),
        "no unauthorized progress write on gate 2 failure"
    );

    // Clean up outside file so git working copy is clean for state-recording
    fs::remove_file(&outside_file).unwrap();

    // 3. Passing convergence: Gate 1 and Gate 2 both pass
    // When no unchecked task remains, raise GoalBackward checkpoint and pause with AwaitOrchestrator
    state.revision = 20;
    state.prompt_sha256 = hash(&fs::read(&prompt).unwrap());
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let surfaces_before_pass = get_surface_hashes();

    let out_pass = run_with_env(
        repo.path(),
        &prompt_rel,
        &["--resume", "--task", &task_id, "--phase", "converge"],
        &base_envs,
    );
    assert_eq!(
        out_pass.status.code(),
        Some(0),
        "passing convergence must exit 0: stderr={}",
        String::from_utf8_lossy(&out_pass.stderr)
    );

    // Both receipts must show pass
    let converge_final = fs::read_to_string(&converge_receipt).unwrap();
    assert!(
        converge_final.contains("overall: pass"),
        "final converge_check must pass: {converge_final}"
    );
    let boundary_final = fs::read_to_string(&boundary_receipt).unwrap();
    assert!(
        boundary_final.contains("overall: pass"),
        "final boundary_check must pass: {boundary_final}"
    );

    let surfaces_after_pass = get_surface_hashes();
    println!("surfaces-before-pass: {surfaces_before_pass:?}");
    println!("surfaces-after-pass: {surfaces_after_pass:?}");
    for (path, h) in &surfaces_after_pass {
        println!("projection-hash: path={} hash={h}", path.display());
    }

    let passed_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        passed_state.last_verified_evidence.as_deref(),
        Some(format!("converge-check:pass;boundary-state-recording:pass;task:{task_id}").as_str()),
        "evidence must record converge-check and boundary-state-recording pass: {:?}",
        passed_state.last_verified_evidence
    );

    assert!(
        passed_state.checkpoint.is_some(),
        "checkpoint must be raised when no unchecked task remains"
    );
    let chk = passed_state.checkpoint.as_ref().unwrap();
    assert_eq!(
        chk.kind,
        CheckpointKind::GoalBackward,
        "checkpoint kind must be GoalBackward"
    );
    assert_eq!(
        chk.checkpoint_id,
        format!("goal-backward-{task_id}"),
        "checkpoint_id must be goal-backward-{task_id}"
    );
    assert_eq!(
        passed_state.next_action,
        NextAction::AwaitOrchestrator {
            checkpoint_id: format!("goal-backward-{task_id}")
        },
        "next action must be await orchestrator with goal-backward checkpoint"
    );

    assert_eq!(
        count_attempt_logs(),
        0,
        "zero provider starts during convergence"
    );
    assert!(
        !root.join("task-cursor.json").exists(),
        "no unauthorized cursor write"
    );
    assert!(
        !root.join("progress.json").exists(),
        "no unauthorized progress write"
    );
}

struct HostDriverFixture {
    repo: TempDir,
    prompt: PathBuf,
    coordinator: PathBuf,
    action: serde_json::Value,
    manifest: dispatch::host_attempt_state::HostAttemptState,
}

impl HostDriverFixture {
    fn open() -> Self {
        Self::open_phase("implement")
    }

    fn open_phase(phase: &str) -> Self {
        Self::open_phase_with_receipt(phase, None)
    }

    /// Open a host attempt for `phase` and write `receipt` as the host result. A TEST or
    /// AUDIT phase without an explicit receipt gets a passing result with valid evidence.
    fn open_phase_with_receipt(phase: &str, receipt: Option<String>) -> Self {
        Self::open_phase_seeded(phase, receipt, None)
    }

    /// Like `open_phase_with_receipt`. `history` adds earlier evidence lines to the review
    /// results and binds the coordinator to the run of the preflight receipt.
    fn open_phase_seeded(phase: &str, receipt: Option<String>, history: Option<&str>) -> Self {
        Self::build(phase, receipt, history, false)
    }

    /// Open an implement attempt on a task that is already ticked and committed, with an
    /// earlier completed host implement attempt on file. The host result is a receipt
    /// only, and it changes nothing in the worktree.
    fn open_committed_implement() -> Self {
        Self::build("implement", None, None, true)
    }

    fn build(phase: &str, receipt: Option<String>, history: Option<&str>, committed: bool) -> Self {
        let repo = TempDir::new().unwrap();
        let root = fs::canonicalize(repo.path()).unwrap();
        let prompt = root.join(".dev/plans/host-driver.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        // The TEST entry of the open runs this command, so the judged result has
        // engine evidence. The audit case records its evidence with the helper.
        let acceptance = if phase == "test" {
            "  - **Acceptance**: `cargo test -p evidence-fixture --lib tests::fixture_ok -- --exact`\n"
        } else {
            ""
        };
        fs::write(&prompt, format!(
            "# Host driver\n\n## Tasks\n\n- [ ] {} — Update implementation.\n  - **Files**: `implementation.txt`\n{acceptance}\n## Test Results\n\n## Review Results\n{}",
            task(1), history.unwrap_or_default())).unwrap();
        fs::write(root.join("implementation.txt"), "before\n").unwrap();
        fs::write(
            root.join(".gitignore"),
            ".dev/pipeline/\n.dev/reports/\nhome/\ncustom/\ntarget/\nhistory-*.log\n",
        )
        .unwrap();
        if matches!(phase, "test" | "audit") {
            write_empty_cargo_package(&root);
        }
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "test"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["config", "commit.gpgsign", "false"],
            vec!["add", "."],
            vec!["commit", "-q", "-m", "fixture"],
        ] {
            assert!(Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap()
                .status
                .success());
        }
        if committed {
            fs::write(root.join("implementation.txt"), "after\n").unwrap();
            for args in [vec!["add", "."], vec!["commit", "-q", "-m", "task work"]] {
                assert!(Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success());
            }
            let head = git_head(&root);
            let text = fs::read_to_string(&prompt).unwrap();
            fs::write(
                &prompt,
                format!(
                    "{}\n## Status\nTask Base Commit: {head}\nTask Final Commit: {head}\n",
                    text.replacen(
                        &format!("- [ ] {} — Update implementation.", task(1)),
                        &format!("- [x] {} — Update implementation. *({head})*", task(1)),
                        1
                    )
                ),
            )
            .unwrap();
        }
        if matches!(phase, "test" | "audit") {
            // The task-level engine run needs the evidence fixture package.
            common::evidence_fixture_package(&root);
            assert!(Command::new("git")
                .current_dir(&root)
                .args(["commit", "-q", "-m", "evidence fixture"])
                .status()
                .unwrap()
                .success());
        }
        if matches!(phase, "test" | "audit") {
            let base = Command::new("git")
                .current_dir(&root)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            // The owned change stays inside the evidence fixture package, so
            // the engine can classify it.
            let owned = root.join("crates/evidence-fixture/src/lib.rs");
            let mut source = fs::read_to_string(&owned).unwrap();
            source.push_str(
                "// package change
",
            );
            fs::write(&owned, source).unwrap();
            assert!(Command::new("git")
                .current_dir(&root)
                .args(["commit", "-q", "-a", "-m", "package change"])
                .status()
                .unwrap()
                .success());
            let head = git_head(&root);
            let text = fs::read_to_string(&prompt).unwrap();
            fs::write(
                &prompt,
                format!(
                    "{text}\n## Status\nTask Base Commit: {}\nTask Final Commit: {head}\n",
                    String::from_utf8_lossy(&base.stdout).trim(),
                ),
            )
            .unwrap();
        }
        let scope = root.join(".dev/pipeline/host-driver");
        fs::create_dir_all(&scope).unwrap();
        if phase == "audit" {
            // The engine record rewrites the task contract, so it runs before
            // the coordinator binds the prompt digest.
            continuity_fixture_engine_record(&scope.join(task(1)), &prompt);
        }
        fs::write(scope.join("preflight.receipt.md"),
            "# pipeline-preflight receipt\nrun_id: run-host\nhost: codex\ndispatch_mode: host-subagent\n").unwrap();
        let mut state = CoordinatorState::new_legacy(
            "host-driver",
            hash(&fs::read(&prompt).unwrap()),
            task(1),
            phase,
        );
        state.profile = ContinuationProfile::CodexStopV1;
        bind_fixture(&mut state, &root);
        state.pinned_host = Some("codex".into());
        state.pinned_mode = Some("host-subagent".into());
        state.claim_attempt("driver-attempt".into()).unwrap();
        state.bind_process(999999, None).unwrap();
        let coordinator = scope.join("coordinator.json");
        let mut bytes = serde_json::to_vec(&state).unwrap();
        if history.is_some() {
            let mut saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            saved["accounting_run"] = serde_json::json!({
                "version":1, "run_id":"run-host", "canonical_worktree":root,
                "plan_scope":"host-driver", "host_session":null, "host_window":null
            });
            bytes = serde_json::to_vec(&saved).unwrap();
        }
        fs::write(&coordinator, bytes).unwrap();
        if matches!(phase, "test" | "audit") {
            let task_scope = scope.join(task(1));
            fs::create_dir_all(&task_scope).unwrap();
            fs::write(task_scope.join("accepted-implement.log.md"), format!(
                "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-01T00:00:00.000Z\nphase: implement\ntask_id: {}\nterminal_state: completed\nexecutor: host-subagent\ntier: standard\n", task(1))).unwrap();
            if phase == "audit" {
                fs::write(task_scope.join("accepted-test.log.md"), format!(
                    "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-01T00:00:01.000Z\nphase: test\ntask_id: {}\nterminal_state: completed\nexecutor: host-subagent\ntier: standard\n", task(1))).unwrap();
            }
        }
        let output = common::gal_command!("pipeline")
            .current_dir(&root)
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .args([
                prompt.to_str().unwrap(),
                "--phase",
                phase,
                "--task",
                &task(1),
                "--dispatch",
                "host-subagent",
                "--receipt",
                "custom/host.receipt.md",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "open status {:?}: {}\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let close = stdout
            .lines()
            .find(|line| line.starts_with("CLOSE:"))
            .expect("durable CLOSE action");
        assert!(close.contains("--require-codex-stop-v1"));
        assert!(!close.contains("--close"));
        let mut action: serde_json::Value = serde_json::from_str(
            close
                .split_once(" '{")
                .unwrap()
                .1
                .strip_suffix("'")
                .map(|tail| format!("{{{tail}"))
                .unwrap()
                .as_str(),
        )
        .unwrap();
        action["binding"]["session_ref"] = serde_json::json!("codex:session-driver");
        let manifest_path = scope
            .join(task(1))
            .join("host-attempts/driver-attempt.json");
        let manifest =
            dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, "driver-attempt")
                .unwrap();
        let sessions = root.join("home/.codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let timestamp = "2099-01-01T00:00:00.000Z";
        let rows = [
            serde_json::json!({"timestamp":timestamp,"type":"session_meta","payload":{
                "id":"session-driver","cwd":root,"thread_source":"subagent",
                "source":{"subagent":{"thread_spawn":{"agent_path":"worker","parent_thread_id":"parent"}}}}}),
            serde_json::json!({"timestamp":timestamp,"type":"turn_context","payload":{
                "model":manifest.model,"effort":manifest.effort.as_deref().unwrap_or("high")}}),
            serde_json::json!({"timestamp":timestamp,"type":"response_item","payload":{
                "type":"message","role":"user","content":[{"type":"input_text","text":manifest.attempt_id}]}}),
            serde_json::json!({"timestamp":timestamp,"type":"response_item","payload":{
                "type":"function_call","name":"apply_patch"}}),
        ];
        fs::write(
            sessions.join("rollout-session-driver.jsonl"),
            rows.iter().map(|v| format!("{v}\n")).collect::<String>(),
        )
        .unwrap();
        fs::create_dir_all(manifest.receipt_path.as_ref().unwrap().parent().unwrap()).unwrap();
        let receipt = receipt.unwrap_or_else(|| match phase {
            "test" => host_phase_receipt("test", "verdict: pass", "pass"),
            "audit" => host_phase_receipt("audit", "<!-- AUDIT_REVIEW: CLEAR -->", "pass"),
            _ => format!(
                "### [{}] 2026-10-15\nverdict: pass\nevidence: Host work delivered.\n",
                task(1)
            ),
        });
        let receipt = if phase == "audit" {
            format!("{receipt}{}", common::audit_receipt_tables(&root, &prompt))
        } else {
            receipt
        };
        fs::write(manifest.receipt_path.as_ref().unwrap(), receipt).unwrap();
        if phase == "implement" && !committed {
            fs::write(root.join("implementation.txt"), "after\n").unwrap();
        }
        if committed {
            let prior = manifest
                .log_path
                .parent()
                .unwrap()
                .join(format!("host_prior-{}-implement.log.md", task(1)));
            fs::write(
                prior,
                format!("GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00.000Z\nterminal_state: completed\nattempt_id: host_prior\nsession_id: s1\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n", task(1)),
            )
            .unwrap();
        }
        Self {
            repo,
            prompt,
            coordinator,
            action,
            manifest,
        }
    }

    fn resume(&self) -> std::process::Output {
        self.resume_action(&self.action)
    }

    fn resume_action(&self, action: &serde_json::Value) -> std::process::Output {
        common::gal_command!("pipeline")
            .current_dir(self.repo.path())
            .env("HOME", self.repo.path().join("home"))
            .env("USERPROFILE", self.repo.path().join("home"))
            .env("CODEX_HOME", self.repo.path().join("home/.codex"))
            .args([
                self.prompt.to_str().unwrap(),
                "--require-codex-stop-v1",
                &action.to_string(),
            ])
            .output()
            .unwrap()
    }

    fn state(&self) -> CoordinatorState {
        serde_json::from_slice(&fs::read(&self.coordinator).unwrap()).unwrap()
    }
}

/// A host TEST or AUDIT result whose `Pipeline Evidence` line passes the structured check.
fn host_phase_receipt(phase: &str, judgment: &str, security_gate: &str) -> String {
    let producer = if phase == "audit" {
        "AUDITOR"
    } else {
        "TESTER"
    };
    format!(
        "### [{task}] 2026-10-15\n{judgment}\nevidence: Host work delivered.\nPipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"driver-attempt\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"{producer}\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"{security_gate}\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"host-gate\",\"premise_id\":\"host-premise\",\"premise_text\":\"host premise\",\"outcome\":\"{security_gate}\",\"findings\":[]}}]}}\n",
        "a".repeat(64),
        "b".repeat(40),
        task = task(1),
    )
}

#[test]
fn driver_host_subagent_cli_round_trip_uses_manifest_paths_and_rejects_replay() {
    let f = HostDriverFixture::open();
    let waiting = fs::read(&f.coordinator).unwrap();
    let output = run(f.repo.path(), &f.prompt, &[]);
    assert!(output.status.success());
    assert_eq!(
        waiting,
        fs::read(&f.coordinator).unwrap(),
        "exited opener stays waiting"
    );
    let output = f.resume();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(f.state().checkpoint.unwrap().consumed_receipt_id.is_some());
    assert!(f.state().active_attempt.is_none());
    let log = fs::read_to_string(&f.manifest.log_path).unwrap();
    assert!(log.starts_with("GAL-DISPATCH-LOG v1"));
    assert!(log.contains("terminal_state:  completed"));
    assert_eq!(
        fs::read_to_string(f.repo.path().join("implementation.txt")).unwrap(),
        "after\n"
    );
    let before = fs::read(&f.coordinator).unwrap();
    assert_refused_for(&f.resume(), "ReceiptReplay");
    assert_eq!(before, fs::read(&f.coordinator).unwrap());
}

/// D-44: a guarded implement close on a committed task, where the host changed nothing,
/// publishes the no-writeback log and passes on the committed-task witness, as the legacy
/// close does.
#[test]
fn driver_host_subagent_implement_close_passes_on_the_committed_task_witness() {
    let f = HostDriverFixture::open_committed_implement();
    let output = f.resume();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log = fs::read_to_string(&f.manifest.log_path).unwrap();
    assert!(
        output.status.success(),
        "status {:?}: {}\n{log}",
        output.status.code(),
        stderr
    );
    assert!(log.contains("terminal_state:  no-writeback"), "{log}");
    assert!(f.state().active_attempt.is_none());
    assert!(f.state().checkpoint.unwrap().consumed_receipt_id.is_some());
    // The close released the receipt lease and the prompt lease, as a passing close does.
    let locks = f.repo.path().join(".dev/pipeline/.locks");
    let held: Vec<_> = fs::read_dir(&locks)
        .map(|entries| {
            entries
                .map(Result::unwrap)
                .flat_map(|entry| {
                    if entry.path().is_dir() {
                        fs::read_dir(entry.path())
                            .unwrap()
                            .map(|file| file.unwrap().path())
                            .collect::<Vec<_>>()
                    } else {
                        vec![entry.path()]
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(held.is_empty(), "leases left behind: {held:?}");
}

/// D-44: without the committed-task witness the no-writeback close still fails, and the
/// no-writeback log is published.
#[test]
fn driver_host_subagent_implement_close_without_the_witness_still_fails() {
    let f = HostDriverFixture::open();
    fs::write(f.repo.path().join("implementation.txt"), "before\n").unwrap();
    let output = f.resume();
    assert!(!output.status.success());
    let log = fs::read_to_string(&f.manifest.log_path).unwrap();
    assert!(log.contains("terminal_state:  no-writeback"), "{log}");
    assert!(f.state().checkpoint.unwrap().consumed_receipt_id.is_none());
}

#[test]
fn driver_host_subagent_rejects_wrong_custody_before_placement() {
    let f = HostDriverFixture::open();
    let before = fs::read(&f.coordinator).unwrap();
    let prompt = fs::read(&f.prompt).unwrap();
    for key in [
        "checkpoint_id",
        "run_id",
        "task_id",
        "phase",
        "attempt_id",
        "session_ref",
        "prompt_sha256",
        "execution_binding_sha256",
        "commit",
    ] {
        let mut action = f.action.clone();
        action["binding"][key] = serde_json::json!("wrong");
        let reason = if key == "checkpoint_id" {
            "CheckpointMismatch"
        } else {
            "ReceiptBindingMismatch"
        };
        assert_refused_for(&f.resume_action(&action), reason);
    }
    let mut action = f.action.clone();
    action["binding"]["expected_revision"] = serde_json::json!(0);
    assert_refused_for(&f.resume_action(&action), "CheckpointMismatch");
    action["binding"]["extra"] = serde_json::json!(true);
    assert_eq!(f.resume_action(&action).status.code(), Some(64));
    assert_eq!(before, fs::read(&f.coordinator).unwrap());
    assert_eq!(prompt, fs::read(&f.prompt).unwrap());
}

#[test]
fn driver_host_subagent_recovers_terminal_publication_without_repeating_placement() {
    let f = HostDriverFixture::open();
    let checkpoint = fs::read(&f.coordinator).unwrap();
    let output = f.resume();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let placed = fs::read(&f.prompt).unwrap();
    fs::write(&f.coordinator, &checkpoint).unwrap();
    fs::write(&f.prompt, b"placement must not run again\n").unwrap();
    let output = f.resume();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(&f.prompt).unwrap(),
        b"placement must not run again\n"
    );
    assert!(!placed.is_empty());
    let mut state: CoordinatorState = serde_json::from_slice(&checkpoint).unwrap();
    let binding = serde_json::from_value(f.action["binding"].clone()).unwrap();
    let custody = state.resume_host_subagent(binding).unwrap();
    state
        .attach_host_subagent_terminal(
            custody,
            dispatch::host_attempt_state::HostTerminalState::Completed,
            hash(&fs::read(&f.manifest.log_path).unwrap()),
        )
        .unwrap();
    let mut action = f.action.clone();
    action["binding"]["expected_revision"] = serde_json::json!(state.revision);
    fs::write(&f.coordinator, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(f.resume_action(&action).status.success());
    assert!(f.state().checkpoint.unwrap().consumed_receipt_id.is_some());
}

#[test]
fn driver_host_subagent_wrong_terminal_digest_cannot_advance() {
    let f = HostDriverFixture::open();
    let checkpoint = fs::read(&f.coordinator).unwrap();
    assert!(f.resume().status.success());
    fs::write(&f.coordinator, &checkpoint).unwrap();
    fs::write(
        f.manifest.log_path.with_extension("terminal.sha256"),
        "0".repeat(64),
    )
    .unwrap();
    assert_refused_for(&f.resume(), "host terminal binding or digest mismatch");
    assert_eq!(checkpoint, fs::read(&f.coordinator).unwrap());
    fs::remove_file(f.manifest.log_path.with_extension("terminal.sha256")).unwrap();
    assert_refused_for(&f.resume(), "host terminal digest unavailable");
    assert_eq!(checkpoint, fs::read(&f.coordinator).unwrap());
    fs::write(
        f.manifest.log_path.with_extension("terminal.sha256"),
        hash(&fs::read(&f.manifest.log_path).unwrap()),
    )
    .unwrap();
    let mut attached: CoordinatorState = serde_json::from_slice(&checkpoint).unwrap();
    attached.host_subagent.as_mut().unwrap().terminal_digest = Some("f".repeat(64));
    fs::write(&f.coordinator, serde_json::to_vec(&attached).unwrap()).unwrap();
    assert_refused_for(&f.resume(), "attached host terminal digest mismatch");
    fs::write(&f.coordinator, &checkpoint).unwrap();
    let ordinary = run(f.repo.path(), &f.prompt, &[]);
    assert!(ordinary.status.success());
    assert_eq!(checkpoint, fs::read(&f.coordinator).unwrap());
}

#[test]
fn driver_host_subagent_test_receipt_writeback_and_retained_lease_recovery() {
    let f = HostDriverFixture::open_phase("test");
    let checkpoint = fs::read(&f.coordinator).unwrap();
    let lock_root = f.repo.path().join(".dev/pipeline/.locks");
    let mut saved_locks = Vec::new();
    for entry in fs::read_dir(&lock_root).unwrap().map(Result::unwrap) {
        if entry.path().is_dir() {
            for file in fs::read_dir(entry.path()).unwrap().map(Result::unwrap) {
                saved_locks.push((
                    file.path().strip_prefix(&lock_root).unwrap().to_path_buf(),
                    fs::read(file.path()).unwrap(),
                ));
            }
        } else {
            saved_locks.push((
                entry.path().strip_prefix(&lock_root).unwrap().to_path_buf(),
                fs::read(entry.path()).unwrap(),
            ));
        }
    }
    let output = f.resume();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let placed = fs::read(&f.prompt).unwrap();
    assert!(String::from_utf8_lossy(&placed).contains("evidence: Host work delivered."));
    for (relative, bytes) in &saved_locks {
        let path = lock_root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    let manifest_path = f
        .coordinator
        .parent()
        .unwrap()
        .join(task(1))
        .join("host-attempts/driver-attempt.json");
    fs::create_dir(manifest_path.with_extension("close-claim")).unwrap();
    fs::write(&f.coordinator, checkpoint).unwrap();
    let output = f.resume();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(placed, fs::read(&f.prompt).unwrap());
    assert!(walkdir(&lock_root).is_empty());
    assert!(!manifest_path.with_extension("close-claim").exists());
}

fn host_verdict_resume_ok(f: &HostDriverFixture) -> std::process::Output {
    let output = f.resume();
    assert!(
        output.status.success(),
        "resume status {:?}: {}\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn host_verdict_pass_advances_to_audit() {
    let f = HostDriverFixture::open_phase("test");
    host_verdict_resume_ok(&f);
    let state = f.state();
    assert!(
        state
            .last_verified_evidence
            .as_deref()
            .is_some_and(|evidence| evidence.starts_with("test-verdict:pass")),
        "{:?}",
        state.last_verified_evidence
    );
    assert!(
        matches!(&state.next_action, NextAction::ResumeTask { phase, .. } if phase == "audit"),
        "{:?}",
        state.next_action
    );
}

#[test]
fn host_verdict_fail_drops_host_terminal_evidence() {
    let f = HostDriverFixture::open_phase_with_receipt(
        "test",
        Some(host_phase_receipt("test", "Verdict: FAIL", "pass")),
    );
    let before = f.state().retry.attempt;
    let output = host_verdict_resume_ok(&f);
    assert!(!String::from_utf8_lossy(&output.stdout).trim().is_empty());
    let state = f.state();
    assert!(
        !state
            .last_verified_evidence
            .as_deref()
            .unwrap_or_default()
            .starts_with("host-terminal:"),
        "{:?}",
        state.last_verified_evidence
    );
    assert_eq!(state.retry.attempt, before + 1);
    assert!(fs::read_to_string(&f.prompt)
        .unwrap()
        .contains(&format!("Retry Handoff — {} / TEST", task(1))));
}

#[test]
fn host_verdict_audit_security_failure_does_not_advance() {
    let f = HostDriverFixture::open_phase_with_receipt(
        "audit",
        Some(host_phase_receipt(
            "audit",
            "<!-- AUDIT_REVIEW: CLEAR -->",
            "fail",
        )),
    );
    host_verdict_resume_ok(&f);
    assert_eq!(
        f.state().next_action,
        NextAction::Blocked {
            reason: "security-or-protected-path-finding".into()
        }
    );
}

#[test]
fn host_verdict_second_resume_is_refused() {
    let f = HostDriverFixture::open_phase("test");
    host_verdict_resume_ok(&f);
    let judged = fs::read(&f.coordinator).unwrap();
    assert_refused_for(&f.resume(), "ReceiptReplay");
    assert_eq!(judged, fs::read(&f.coordinator).unwrap());
}

#[test]
fn guarded_retry_handoff_opens_on_failed_test_and_resolves_on_pass() {
    let task_id = task(1);
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    write_empty_cargo_package(repo.path());
    fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();

    let conv_dir = repo.path().join("plugins/gal-core/conventions");
    fs::create_dir_all(&conv_dir).unwrap();
    fs::write(
        conv_dir.join("task-quality.md"),
        "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
    )
    .unwrap();
    let agents_dir = repo.path().join("plugins/gal-core/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    for (name, body) in [
        ("golem-implementer", "---\nname: golem-implementer\n---\n"),
        ("golem-tester", "---\nname: golem-tester\n---\n"),
        ("golem-auditor", "---\nname: golem-auditor\n---\n"),
    ] {
        fs::write(agents_dir.join(format!("{name}.agent.md")), body).unwrap();
    }

    let target_dir = repo.path().join("crates/pipeline/src");
    fs::create_dir_all(&target_dir).unwrap();
    fs::write(target_dir.join("task_spec.rs"), b"// original content\n").unwrap();
    let state_md = repo.path().join(".dev/state.md");
    fs::create_dir_all(state_md.parent().unwrap()).unwrap();
    fs::write(
        &state_md,
        "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());
    let head_out = Command::new("git")
        .current_dir(repo.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let base = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    let head = commit_owned_package_change(repo.path());

    // No `### Handoff Notes` yet, so the first failure must create the section.
    let prompt_dir = repo.path().join(".dev/plans");
    fs::create_dir_all(&prompt_dir).unwrap();
    let prompt = prompt_dir.join("continuity.prompt.md");
    let probe_id = task_id.replacen('T', "TP", 1);
    let prompt_content = format!(
        "# Plan Prompt: Continuity\n\n\
        ## Files to Create or Modify\n\n\
        - `crates/pipeline/src/task_spec.rs`\n\n\
        ## Tasks\n\n\
        - [ ] {task_id} — Task goal description.\n  \
          - Targets: `crates/pipeline/src/task_spec.rs`\n  \
          - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
          - Change: Implement retry handoff.\n  \
          - Acceptance: Verifies handoff transitions.\n\n\
        ## Status\n\n\
        Workflow: IMPLEMENT\n\
        Task Base Commit: {base}\n\
        Task Final Commit: {head}\n\n\
        ## Test Results\n\n\
        ## Review Results\n\n\
        ## Test Plan\n\n\
        | ID | Type | Description | Covers |\n\
        | --- | --- | --- | --- |\n\
        | {probe_id} | integration | Continuity probe | {task_id} |\n"
    );
    let prompt_content = add_verification_contract(prompt_content, &task_id);
    fs::write(&prompt, &prompt_content).unwrap();

    let fixture_dir = ensure_fixture_executor();
    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{
            "executorRouting": {
                "executors": { "agy": "gemini-2.5-pro" },
                "pipeline": {
                    "TESTER": { "executor": "agy" },
                    "AUDITOR": { "executor": "agy" },
                    "CODER": { "executor": "agy" }
                }
            }
        }"#,
    )
    .unwrap();
    let mut paths = vec![fixture_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    let home_str = user_home.path().as_os_str();
    let key_str = std::ffi::OsStr::new("mock-gemini-key");
    let base_envs: [(&str, &std::ffi::OsStr); 4] = [
        ("USERPROFILE", home_str),
        ("HOME", home_str),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", key_str),
    ];

    let root = repo.path().join(".dev/pipeline/continuity");
    fs::create_dir_all(&root).unwrap();
    let coordinator_path = root.join("coordinator.json");
    let prompt_hash = hash(&fs::read(&prompt).unwrap());

    let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, &task_id, "test");
    state.profile = ContinuationProfile::CodexStopV1;
    bind_fixture(&mut state, &root);
    state.revision = 1;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "test".into(),
    };
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let fail_receipt =
        format!("### [{task_id}] 2026-09-29\n\nVerdict: FAIL\nEvidence: test assertion failed\n");
    let pass_receipt =
        format!("### [{task_id}] 2026-09-29\n\nVerdict: PASS\nEvidence: test passed\n");
    let approve_receipt = format!(
        "### [{task_id}] 2026-09-29\n\nVerdict: APPROVE\n<!-- AUDIT_REVIEW: CLEAR -->\nEvidence: audit passed\n"
    );
    let protected_receipt = format!(
        "### [{task_id}] 2026-09-29\n\nVerdict: REJECT\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\nEvidence: Protected Path finding in plugins/gal-core/conventions/\n"
    );

    let envs_with = |test: &str, audit: &str| -> Vec<(&str, std::ffi::OsString)> {
        base_envs
            .iter()
            .map(|(k, v)| (*k, v.to_os_string()))
            .chain([
                ("MOCK_TEST_RECEIPT", std::ffi::OsString::from(test)),
                ("MOCK_AUDIT_RECEIPT", std::ffi::OsString::from(audit)),
            ])
            .collect()
    };
    let run_test_phase = |envs: &[(&str, std::ffi::OsString)]| {
        let borrowed: Vec<(&str, &std::ffi::OsStr)> =
            envs.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        run_with_env(
            repo.path(),
            &prompt,
            &["--resume", "--task", &task_id, "--phase", "test"],
            &borrowed,
        )
    };

    let out_fail = run_test_phase(&envs_with(&fail_receipt, &approve_receipt));
    assert_eq!(
        out_fail.status.code(),
        Some(0),
        "failing test records retry: stderr={}",
        String::from_utf8_lossy(&out_fail.stderr)
    );
    let after_fail = fs::read_to_string(&prompt).unwrap();
    assert_eq!(
        after_fail
            .matches(&format!("#### Retry Handoff — {} / TEST", tid(1)))
            .count(),
        1,
        "one TEST handoff block after failure"
    );
    let open = pipeline::task_spec::extract_open_retry_handoff(&after_fail, &task_id)
        .expect("failing test leaves one OPEN handoff");
    assert_eq!(open.origin_phase, "TEST");
    assert!(
        after_fail.contains("## Status") && after_fail.contains("### Handoff Notes"),
        "handoff sits under ## Status > ### Handoff Notes"
    );
    let failed_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        failed_state.next_action,
        NextAction::RetryTask {
            task_id: task_id.clone(),
            phase: "fix".into(),
            attempt: 1,
        },
        "failing test returns implement fix action"
    );
    assert!(
        failed_state.active_attempt.is_none(),
        "the normal closed path retires the driver envelope"
    );

    state.phase = "test".into();
    state.revision = 10;
    state.retry.attempt = 0;
    state.active_attempt = None;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "test".into(),
    };
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let out_pass = run_test_phase(&envs_with(&pass_receipt, &approve_receipt));
    assert_eq!(
        out_pass.status.code(),
        Some(0),
        "passing test and audit succeed: stderr={}",
        String::from_utf8_lossy(&out_pass.stderr)
    );
    let after_pass = fs::read_to_string(&prompt).unwrap();
    assert!(
        matches!(
            pipeline::task_spec::extract_open_retry_handoff(&after_pass, &task_id),
            Err(pipeline::task_spec::RetryHandoffError::NotFound { .. })
        ),
        "passing test leaves no OPEN handoff"
    );
    assert_eq!(
        after_pass.matches("- Status: RESOLVED").count(),
        1,
        "resolved block is kept as history"
    );
    assert_eq!(
        after_pass
            .matches(&format!("#### Retry Handoff — {} / TEST", tid(1)))
            .count(),
        1,
        "resolve does not add a second block"
    );

    state.phase = "test".into();
    state.revision = 20;
    state.retry.attempt = 0;
    state.active_attempt = None;
    state.next_action = NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "test".into(),
    };
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();

    let out_protected = run_test_phase(&envs_with(&pass_receipt, &protected_receipt));
    assert_eq!(out_protected.status.code(), Some(0));
    let protected_state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        protected_state.next_action,
        NextAction::Blocked {
            reason: "security-or-protected-path-finding".into(),
        }
    );
    let after_protected = fs::read_to_string(&prompt).unwrap();
    assert_eq!(
        after_protected
            .matches(&format!("#### Retry Handoff — {} / AUDIT", tid(1)))
            .count(),
        0,
        "Protected Path stop writes no AUDIT handoff"
    );
}

fn git_head(path: &Path) -> String {
    let out = Command::new("git")
        .current_dir(path)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn attempt_log_count(root: &Path, task_id: &str) -> usize {
    let dir = root.join(task_id);
    if !dir.exists() {
        return 0;
    }
    fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .count()
}

/// Opens a fix fixture and records a semantic checkpoint of `kind` bound to HEAD.
fn checkpoint_fixture(task_id: &str, kind: CheckpointKind) -> (TempDir, PathBuf, PathBuf) {
    let (repo, prompt, coordinator_path) = open_fix_fixture(task_id);
    let head = git_head(repo.path());
    let mut state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    state
        .checkpoint(format!("chk-{kind:?}"), kind, Some(head))
        .unwrap();
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
    (repo, prompt, coordinator_path)
}

/// Writes an orchestrator receipt that answers the open checkpoint.
fn write_checkpoint_receipt(
    root: &Path,
    coordinator_path: &Path,
    accepted: bool,
    commit: Option<String>,
) -> PathBuf {
    let state: CoordinatorState =
        serde_json::from_slice(&fs::read(coordinator_path).unwrap()).unwrap();
    let checkpoint = state.checkpoint.as_ref().unwrap();
    let receipt = CheckpointReceipt {
        receipt_id: format!("rcpt-{}", checkpoint.checkpoint_id),
        checkpoint_id: checkpoint.checkpoint_id.clone(),
        revision: checkpoint.revision,
        prompt_sha256: checkpoint.prompt_sha256.clone(),
        execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
        commit,
        accepted,
    };
    let receipt_path = root.join("orchestrator-receipt.json");
    fs::write(&receipt_path, serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();
    receipt_path
}

#[test]
fn boundary_widening_receipt_recheck_failure_blocks_and_consumes() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) =
        checkpoint_fixture(&task_id, CheckpointKind::BoundaryWidening);
    let root = repo.path().join(".dev/pipeline/continuity");
    let head = git_head(repo.path());
    fs::write(
        repo.path().join("crates/pipeline/src/outside_target.txt"),
        b"x",
    )
    .unwrap();
    let receipt_path = write_checkpoint_receipt(&root, &coordinator_path, true, Some(head));
    let logs_before = attempt_log_count(&root, &task_id);

    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "bound receipt submission must record the recheck result: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        state.next_action,
        NextAction::Blocked {
            reason: "boundary-widening-recheck-failed".into()
        }
    );
    assert_boundary_refused(&root, "crates/pipeline/src/outside_target.txt");
    assert!(state
        .checkpoint
        .as_ref()
        .is_some_and(|c| c.consumed_receipt_id.is_some()));
    assert!(
        !receipt_path.exists(),
        "receipt must be removed on consumption"
    );
    assert_eq!(
        attempt_log_count(&root, &task_id),
        logs_before,
        "recheck must not dispatch"
    );
}

#[test]
fn boundary_widening_rejected_receipt_blocks_as_boundary_violation() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) =
        checkpoint_fixture(&task_id, CheckpointKind::BoundaryWidening);
    let root = repo.path().join(".dev/pipeline/continuity");
    let head = git_head(repo.path());
    let receipt_path = write_checkpoint_receipt(&root, &coordinator_path, false, Some(head));

    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "rejected receipt is consumed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(
        state.next_action,
        NextAction::Blocked {
            reason: "boundary-violation".into()
        }
    );
    assert!(state
        .checkpoint
        .as_ref()
        .is_some_and(|c| c.consumed_receipt_id.is_some()));
    assert!(!receipt_path.exists());
}

#[test]
fn boundary_widening_recheck_pass_starts_test_without_attempt() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) =
        checkpoint_fixture(&task_id, CheckpointKind::BoundaryWidening);
    let root = repo.path().join(".dev/pipeline/continuity");
    let head = git_head(repo.path());
    let receipt_path = write_checkpoint_receipt(&root, &coordinator_path, true, Some(head));
    let logs_before = attempt_log_count(&root, &task_id);

    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "passing recheck must succeed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert_eq!(state.phase, "test");
    assert_eq!(
        state.next_action,
        NextAction::StartTask {
            task_id: task_id.clone(),
            phase: "test".into()
        }
    );
    assert_eq!(
        attempt_log_count(&root, &task_id),
        logs_before,
        "recheck must not dispatch"
    );
    assert!(!receipt_path.exists());
}

#[test]
fn goal_backward_receipt_submit_refuses_and_stays_unconsumed() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) =
        checkpoint_fixture(&task_id, CheckpointKind::GoalBackward);
    let root = repo.path().join(".dev/pipeline/continuity");
    let head = git_head(repo.path());
    let receipt_path = write_checkpoint_receipt(&root, &coordinator_path, true, Some(head));

    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("pipeline-handback-check"),
        "refusal must name pipeline-handback-check: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert!(state
        .checkpoint
        .as_ref()
        .is_some_and(|c| c.consumed_receipt_id.is_none()));
    assert!(
        receipt_path.exists(),
        "goal-backward receipt must stay on disk"
    );
}

#[test]
fn boundary_widening_unbound_or_stale_receipt_fails_and_stays_unconsumed() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) = open_fix_fixture(&task_id);
    let mut state: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    state
        .checkpoint(
            format!("chk-{:?}", CheckpointKind::BoundaryWidening),
            CheckpointKind::BoundaryWidening,
            None,
        )
        .unwrap();
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
    let root = repo.path().join(".dev/pipeline/continuity");
    let receipt_path = write_checkpoint_receipt(&root, &coordinator_path, true, None);

    let out = run(repo.path(), &prompt, &["--submit-checkpoint-receipt"]);
    assert_ne!(out.status.code(), Some(0));
    assert_refused_for(&out, "boundary-widening checkpoint commit binding mismatch");
    let state_after: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    assert!(state_after
        .checkpoint
        .as_ref()
        .is_some_and(|c| c.consumed_receipt_id.is_none()));
    assert!(receipt_path.exists(), "unbound receipt must stay on disk");

    let (repo2, prompt2, coordinator_path2) = open_fix_fixture(&task_id);
    let mut state2: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path2).unwrap()).unwrap();
    let stale_commit = "0123456789abcdef0123456789abcdef01234567".to_string();
    state2
        .checkpoint(
            format!("chk-{:?}", CheckpointKind::BoundaryWidening),
            CheckpointKind::BoundaryWidening,
            Some(stale_commit.clone()),
        )
        .unwrap();
    fs::write(
        &coordinator_path2,
        serde_json::to_vec_pretty(&state2).unwrap(),
    )
    .unwrap();
    let root2 = repo2.path().join(".dev/pipeline/continuity");
    let receipt_path2 =
        write_checkpoint_receipt(&root2, &coordinator_path2, true, Some(stale_commit));

    let out2 = run(repo2.path(), &prompt2, &["--submit-checkpoint-receipt"]);
    assert_ne!(out2.status.code(), Some(0));
    assert_refused_for(
        &out2,
        "boundary-widening checkpoint commit binding mismatch",
    );
    let state_after2: CoordinatorState =
        serde_json::from_slice(&fs::read(&coordinator_path2).unwrap()).unwrap();
    assert!(state_after2
        .checkpoint
        .as_ref()
        .is_some_and(|c| c.consumed_receipt_id.is_none()));
    assert!(receipt_path2.exists(), "stale receipt must stay on disk");
}

struct FixRecoveryRun {
    repo: TempDir,
    prompt: PathBuf,
    root: PathBuf,
    coordinator_path: PathBuf,
    task_id: String,
    home: TempDir,
    path_value: std::ffi::OsString,
    /// The mock variable that makes a failing run fail.
    failure_variable: &'static str,
}

impl FixRecoveryRun {
    fn new() -> Self {
        Self::build(false)
    }

    /// Make a failing run end in a failure that is not redispatched: the mock
    /// completes but leaves every allowlisted file unchanged.
    fn without_redispatch(mut self) -> Self {
        self.failure_variable = "MOCK_UNRELATED_CHANGE";
        self
    }

    fn new_host() -> Self {
        Self::build(true)
    }

    fn build(host: bool) -> Self {
        let task_id = task(1);
        let (repo, prompt, coordinator_path) = open_fix_fixture_with_map(&task_id, true);
        let root = repo.path().join(".dev/pipeline/continuity");
        let home = TempDir::new().unwrap();
        let cfg_dir = home.path().join(".gal/config");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
        )
        .unwrap();
        let mut paths = vec![ensure_fixture_executor().to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let run = Self {
            repo,
            prompt,
            root,
            coordinator_path,
            task_id,
            home,
            path_value: std::env::join_paths(paths).unwrap(),
            failure_variable: "MOCK_EXIT_FAILURE",
        };
        let mut state = run.state();
        state.activate_codex_stop_v1("token".into()).unwrap();
        state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
            version: 1,
            run_id: "run-fix-recovery".into(),
            canonical_worktree: "worktree".into(),
            plan_scope: "continuity".into(),
            host_session: None,
            host_window: None,
        });
        fs::write(
            run.root.join("preflight.receipt.md"),
            format!(
                "host: {}\ndispatch_mode: {}\nrun_id: run-fix-recovery\nexecution_binding_sha256: {}\noverall: pass\n",
                if host { "codex" } else { "none" },
                if host { "host-subagent" } else { "routed" },
                state.execution_binding.as_ref().unwrap().digest().unwrap()
            ),
        )
        .unwrap();
        run.write_state(&state);
        run
    }

    fn state(&self) -> CoordinatorState {
        serde_json::from_slice(&fs::read(&self.coordinator_path).unwrap()).unwrap()
    }

    fn write_state(&self, state: &CoordinatorState) {
        fs::write(
            &self.coordinator_path,
            serde_json::to_vec_pretty(state).unwrap(),
        )
        .unwrap();
    }

    fn run(&self, args: &[&str], failing: bool) -> std::process::Output {
        let home = self.home.path().as_os_str();
        let mut envs: Vec<(&str, &std::ffi::OsStr)> = vec![
            ("USERPROFILE", home),
            ("HOME", home),
            ("PATH", &self.path_value),
            ("GEMINI_API_KEY", std::ffi::OsStr::new("mock-gemini-key")),
        ];
        if failing {
            envs.push((self.failure_variable, std::ffi::OsStr::new("1")));
        }
        run_with_env(self.repo.path(), &self.prompt, args, &envs)
    }

    fn resume_fix(&self, failing: bool) -> std::process::Output {
        self.run(
            &["--resume", "--task", &self.task_id, "--phase", "fix"],
            failing,
        )
    }

    fn logs(&self) -> usize {
        fs::read_dir(self.root.join(&self.task_id))
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
                    .count()
            })
            .unwrap_or(0)
    }

    /// The only operation key directory of the task.
    fn operation(&self) -> PathBuf {
        let operations = self.root.join(&self.task_id).join("operations");
        let mut found: Vec<_> = fs::read_dir(operations)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(found.len(), 1, "one operation key: {found:?}");
        found.remove(0)
    }

    fn attempts(&self) -> Vec<PathBuf> {
        let mut found: Vec<_> = fs::read_dir(self.operation())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().is_some_and(|n| n != "lineages"))
            .collect();
        found.sort();
        found
    }

    fn json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn snapshot(directory: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    /// Put the coordinator back to the open envelope the predecessor claim names.
    fn reopen_envelope(
        &self,
        before: &CoordinatorState,
        claim: &serde_json::Value,
    ) -> CoordinatorState {
        let mut state = before.clone();
        state.active_attempt =
            Some(serde_json::from_value(claim["driver_attempt"].clone()).unwrap());
        state.revision = claim["coordinator_revision"].as_u64().unwrap();
        state.next_action = NextAction::ResumeTask {
            task_id: self.task_id.clone(),
            phase: "fix".into(),
        };
        self.write_state(&state);
        state
    }

    /// Rewrite the result and terminal records of a completed predecessor as the
    /// original runtime writes them for a fix that never reached the provider.
    fn rewrite_as_not_started(&self, attempt: &Path) {
        let mut result = Self::json(&attempt.join("result.json"));
        result["outcome"] = serde_json::json!({"kind":"not_started","stage":"pre_provider","error":"the fix stopped before the provider boundary","provider_not_launched":true});
        let result_bytes = serde_json::to_vec(&result).unwrap();
        fs::write(attempt.join("result.json"), &result_bytes).unwrap();
        let mut terminal = Self::json(&attempt.join("terminal.json"));
        terminal["result_sha256"] = hash(&result_bytes).into();
        terminal["driver_closure"]["provider_not_launched"] = true.into();
        fs::write(
            attempt.join("terminal.json"),
            serde_json::to_vec(&terminal).unwrap(),
        )
        .unwrap();
    }

    fn evidence(&self, attempt: &Path, revision: u64) -> String {
        let key = self
            .operation()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let id = attempt.file_name().unwrap().to_string_lossy().into_owned();
        let runtime = format!(
            ".dev/pipeline/continuity/{}/operations/{key}/{id}",
            self.task_id
        );
        let refs: Vec<_> = ["claim", "result", "terminal"]
            .iter()
            .filter(|kind| attempt.join(format!("{kind}.json")).exists())
            .map(|kind| {
                let bytes = fs::read(attempt.join(format!("{kind}.json"))).unwrap();
                serde_json::json!({"kind":kind,"path":format!("{runtime}/{kind}.json"),"sha256":hash(&bytes)})
            })
            .collect();
        let value = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":id,"expected_revision":revision,"operation_key":key,"binding_digest":key,"reason":"the fix did not reach the provider","refs":refs});
        let relative = format!(
            ".dev/pipeline/continuity/{}/recovery/{id}.json",
            self.task_id
        );
        let path = self.repo.path().join(&relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
        relative
    }

    fn recover(&self, attempt: &Path, evidence: &str) -> std::process::Output {
        let id = attempt.file_name().unwrap().to_string_lossy().into_owned();
        self.run(
            &[
                "--phase",
                "implement",
                "--fix",
                "--recover-attempt",
                &id,
                "--recovery-evidence",
                evidence,
            ],
            false,
        )
    }
}

fn stderr_text(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn guarded_fix_recovery_consumes_one_successor_only_for_a_never_started_fix() {
    let run = FixRecoveryRun::new().without_redispatch();
    let before = run.state();

    // A fix that reached the provider keeps today's refusal on a normal retry.
    let out = run.resume_fix(true);
    assert_ne!(out.status.code(), Some(0));
    let attempts = run.attempts();
    assert_eq!(attempts.len(), 1);
    let predecessor = attempts[0].clone();
    let claim = FixRecoveryRun::json(&predecessor.join("claim.json"));
    assert_eq!(claim["binding"]["authority"]["kind"], "fix");
    assert!(claim["predecessor_attempt_id"].is_null());
    let result = FixRecoveryRun::json(&predecessor.join("result.json"));
    assert_eq!(result["outcome"]["kind"], "unknown");
    let terminal = FixRecoveryRun::json(&predecessor.join("terminal.json"));
    assert_eq!(terminal["driver_closure"]["provider_not_launched"], false);
    let logs = run.logs();
    let out = run.resume_fix(false);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr_text(&out).contains("fix-mode replay refused"),
        "stderr: {}",
        stderr_text(&out)
    );
    assert_eq!(
        run.attempts().len(),
        1,
        "a refused replay writes no operation records"
    );
    assert_eq!(run.logs(), logs, "a refused replay starts no provider");

    // A fix that crossed the provider boundary is never replayed here.
    let open = run.reopen_envelope(&before, &claim);
    let evidence = run.evidence(&predecessor, open.revision);
    let old_bytes = FixRecoveryRun::snapshot(&predecessor);
    let out = run.recover(&predecessor, &evidence);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr_text(&out).contains("recovery terminal outcome is not trusted"),
        "stderr: {}",
        stderr_text(&out)
    );
    assert_eq!(FixRecoveryRun::snapshot(&predecessor), old_bytes);
    assert_eq!(run.state(), open);
    assert_eq!(run.logs(), logs);

    // A bare death leaves no result or terminal, and the refusal names the missing fact.
    fs::remove_file(predecessor.join("terminal.json")).unwrap();
    fs::remove_file(predecessor.join("result.json")).unwrap();
    let bare = run.evidence(&predecessor, open.revision);
    let out = run.recover(&predecessor, &bare);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr_text(&out).contains("recovery result.json unavailable"),
        "stderr: {}",
        stderr_text(&out)
    );
    assert_eq!(run.state(), open);
    assert_eq!(run.attempts().len(), 1);
    for (name, bytes) in &old_bytes {
        fs::write(predecessor.join(name), bytes).unwrap();
    }

    // Runtime records of a fix that never launched allow one explicit successor.
    run.rewrite_as_not_started(&predecessor);
    let evidence = run.evidence(&predecessor, open.revision);
    let predecessor_bytes = FixRecoveryRun::snapshot(&predecessor);
    let out = run.recover(&predecessor, &evidence);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}\nstdout: {}",
        stderr_text(&out),
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(FixRecoveryRun::snapshot(&predecessor), predecessor_bytes);
    assert_eq!(
        run.logs(),
        logs + 1,
        "the successor starts the provider once"
    );
    let attempts = run.attempts();
    assert_eq!(attempts.len(), 2);
    let successor = attempts.iter().find(|p| **p != predecessor).unwrap();
    let successor_claim = FixRecoveryRun::json(&successor.join("claim.json"));
    let predecessor_id = predecessor
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        successor_claim["original_lineage_id"],
        predecessor_id.as_str()
    );
    assert_eq!(
        successor_claim["predecessor_attempt_id"],
        predecessor_id.as_str()
    );
    assert_eq!(successor_claim["operation_key"], claim["operation_key"]);
    assert!(run
        .operation()
        .join("lineages")
        .join(&predecessor_id)
        .join("successor.json")
        .is_file());
    assert!(run.state().active_attempt.is_none());

    // A second recovery of the same predecessor is refused.
    let reopened = run.reopen_envelope(&before, &claim);
    let after = FixRecoveryRun::snapshot(&predecessor);
    let second = run.evidence(&predecessor, reopened.revision);
    let out = run.recover(&predecessor, &second);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr_text(&out).contains("recovery successor already exists"),
        "stderr: {}",
        stderr_text(&out)
    );
    assert_eq!(FixRecoveryRun::snapshot(&predecessor), after);
    assert_eq!(run.attempts().len(), 2);
    assert_eq!(run.state(), reopened);
}

#[test]
fn guarded_fix_recovery_refuses_baseline_binding_ceiling_and_manual_stop() {
    let run = FixRecoveryRun::new().without_redispatch();
    let before = run.state();
    assert_ne!(run.resume_fix(true).status.code(), Some(0));
    let predecessor = run.attempts().remove(0);
    let claim = FixRecoveryRun::json(&predecessor.join("claim.json"));
    run.rewrite_as_not_started(&predecessor);
    let open = run.reopen_envelope(&before, &claim);
    let evidence = run.evidence(&predecessor, open.revision);
    let logs = run.logs();
    let old_bytes = FixRecoveryRun::snapshot(&predecessor);
    let target = run.repo.path().join("crates/pipeline/src/task_spec.rs");
    let committed = fs::read(&target).unwrap();
    let prompt_bytes = fs::read(&run.prompt).unwrap();
    let check_refused = |expected: &str| {
        let out = run.recover(&predecessor, &evidence);
        assert_ne!(out.status.code(), Some(0));
        assert!(
            stderr_text(&out).contains(expected),
            "expected {expected}: {}",
            stderr_text(&out)
        );
        assert_eq!(run.attempts().len(), 1, "no successor attempt");
        assert!(!run.operation().join("lineages").exists());
        assert_eq!(FixRecoveryRun::snapshot(&predecessor), old_bytes);
        assert_eq!(run.logs(), logs, "no provider start");
    };

    // The same HEAD with different allowlisted file bytes is another baseline.
    fs::write(&target, b"// edited without a commit\n").unwrap();
    let before_refusal = run.state();
    check_refused("recovery fix baseline differs from the predecessor operation");
    assert_eq!(run.state(), before_refusal);
    fs::write(&target, &committed).unwrap();

    // A changed prompt is not the predecessor binding.
    fs::write(
        &run.prompt,
        [prompt_bytes.as_slice(), b"\nextra\n"].concat(),
    )
    .unwrap();
    check_refused("recovery fix authority differs from the predecessor operation");
    fs::write(&run.prompt, &prompt_bytes).unwrap();
    assert_eq!(run.state(), open);

    // The retry ceiling and a manual stop still refuse every successor.
    let mut ceiling = open.clone();
    ceiling.retry.attempt = 3;
    ceiling.retry.max_attempts = 3;
    run.write_state(&ceiling);
    check_refused("recovery transition refused");
    assert_eq!(run.state(), ceiling);
    let mut stopped = open.clone();
    stopped.next_action = NextAction::Blocked {
        reason: "manual-stop".into(),
    };
    run.write_state(&stopped);
    check_refused("recovery transition refused");
    assert_eq!(run.state(), stopped);

    // Without a stop the successor is consumed exactly once.
    run.write_state(&open);
    let out = run.recover(&predecessor, &evidence);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_text(&out));
    assert_eq!(run.attempts().len(), 2);
}

#[test]
fn guarded_fix_host_open_never_proves_non_launch() {
    let run = FixRecoveryRun::new_host();
    // The guarded host open of a fix stops at the OPEN boundary and keeps its refusal.
    let out = run.resume_fix(false);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr_text(&out).contains("guarded host open custody mismatch"),
        "stderr: {}",
        stderr_text(&out)
    );
    let attempts = run.attempts();
    assert_eq!(attempts.len(), 1);
    let predecessor = attempts[0].clone();
    let result = FixRecoveryRun::json(&predecessor.join("result.json"));
    assert_eq!(result["outcome"]["kind"], "unknown");
    let terminal = FixRecoveryRun::json(&predecessor.join("terminal.json"));
    assert_eq!(terminal["driver_closure"]["provider_not_launched"], false);

    // The envelope stays open, and the OPEN boundary never proves non-launch.
    let open = run.state();
    assert!(open.active_attempt.is_some());
    let evidence = run.evidence(&predecessor, open.revision);
    let old_bytes = FixRecoveryRun::snapshot(&predecessor);
    let logs = run.logs();
    let out = run.recover(&predecessor, &evidence);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr_text(&out).contains("recovery terminal outcome is not trusted"),
        "stderr: {}",
        stderr_text(&out)
    );
    assert_eq!(run.state(), open);
    assert_eq!(run.attempts().len(), 1);
    assert_eq!(FixRecoveryRun::snapshot(&predecessor), old_bytes);
    assert_eq!(run.logs(), logs);
}

#[test]
fn legacy_host_close_with_fix_does_not_consume_the_fingerprint() {
    let run = FixRecoveryRun::new();
    let fingerprint = run
        .root
        .join(&run.task_id)
        .join(format!("{}-implement.sha256", run.task_id));
    assert!(!fingerprint.exists());
    let output = common::gal_command!("pipeline")
        .current_dir(run.repo.path())
        .args([
            run.prompt.to_str().unwrap(),
            "--phase",
            "implement",
            "--task",
            &run.task_id,
            "--fix",
            "--close",
            "missing-attempt",
            "--session",
            "codex:session-close",
        ])
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0), "a wrong custody is refused");
    assert_refused_for(&output, "preflight receipt does not pin a host");
    assert!(
        !fingerprint.exists(),
        "a close does not consume the fingerprint"
    );
    assert!(
        !run.root.join(&run.task_id).join("operations").exists(),
        "a close creates no operation lineage"
    );
}

fn continuity_fixture_engine_record(task_dir: &Path, prompt: &Path) {
    common::evidence_fixture_engine_pointer(task_dir, prompt);
}

/// One routed TEST or AUDIT run of the format resend cases. The mock executor
/// runs in script mode, and the fixture test unit appends one line to the
/// launch log each time the engine starts it.
struct ResendRun {
    repo: TempDir,
    _home: TempDir,
    script: TempDir,
    prompt: PathBuf,
    coordinator: PathBuf,
    task: String,
    envs: Vec<(String, std::ffi::OsString)>,
}

impl ResendRun {
    fn new() -> Self {
        let task_id = task(1);
        let repo = TempDir::new().unwrap();
        init_git_repo(repo.path());
        write_empty_cargo_package(repo.path());
        fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
        let conv_dir = repo.path().join("plugins/gal-core/conventions");
        fs::create_dir_all(&conv_dir).unwrap();
        fs::write(
            conv_dir.join("task-quality.md"),
            "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
        )
        .unwrap();
        let agents_dir = repo.path().join("plugins/gal-core/agents");
        fs::create_dir_all(&agents_dir).unwrap();
        for name in ["golem-implementer", "golem-tester", "golem-auditor"] {
            fs::write(
                agents_dir.join(format!("{name}.agent.md")),
                format!("---\nname: {name}\n---\n"),
            )
            .unwrap();
        }
        let target_dir = repo.path().join("crates/pipeline/src");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("task_spec.rs"), b"// original content\n").unwrap();
        let state_md = repo.path().join(".dev/state.md");
        fs::create_dir_all(state_md.parent().unwrap()).unwrap();
        fs::write(
            &state_md,
            "# State\n\n| continuity | .dev/plans/continuity.prompt.md |\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(repo.path())
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        let base = git(&["rev-parse", "HEAD"]);
        // The fixture case appends one line per launch to the file that the
        // RESEND_LAUNCH_LOG variable names, and fails when RESEND_FAIL_UNIT is set.
        fs::write(
            repo.path().join("src/lib.rs"),
            format!(
                "#[test]\n{} fixture_case() {{\n    if let Ok(path) = std::env::var(\"RESEND_LAUNCH_LOG\") {{\n        use std::io::Write as _;\n        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();\n        writeln!(file, \"launch\").unwrap();\n    }}\n    assert!(std::env::var_os(\"RESEND_FAIL_UNIT\").is_none(), \"fixture unit failure\");\n}}\n",
                "fn"
            ),
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "package change"]);
        let head = git(&["rev-parse", "HEAD"]);
        let prompt_dir = repo.path().join(".dev/plans");
        fs::create_dir_all(&prompt_dir).unwrap();
        let prompt = prompt_dir.join("continuity.prompt.md");
        let probe_id = task_id.replacen('T', "TP", 1);
        let prompt_content = format!(
            "# Plan Prompt: Continuity\n\n\
            ## Files to Create or Modify\n\n\
            - `crates/pipeline/src/task_spec.rs`\n\n\
            ## Tasks\n\n\
            - [ ] {task_id} — Task goal description.\n  \
              - Targets: `crates/pipeline/src/task_spec.rs`\n  \
              - **Files**: `crates/pipeline/src/task_spec.rs`\n  \
              - Change: Implement test and audit segments.\n  \
              - Acceptance: Verifies all transitions.\n\n\
            ## Status\n\n\
            Workflow: IMPLEMENT\n\
            Task Base Commit: {base}\n\
            Task Final Commit: {head}\n\n\
            ## Test Results\n\n\
            ## Review Results\n\n\
            ## Test Plan\n\n\
            | ID | Type | Description | Covers |\n\
            | --- | --- | --- | --- |\n\
            | {probe_id} | integration | Continuity probe | {task_id} |\n"
        );
        fs::write(&prompt, add_verification_contract(prompt_content, &task_id)).unwrap();
        let home = TempDir::new().unwrap();
        let cfg_dir = home.path().join(".gal/config");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"TESTER":{"executor":"agy"},"AUDITOR":{"executor":"agy"},"CODER":{"executor":"agy"}}}}"#,
        )
        .unwrap();
        let mut paths = vec![ensure_fixture_executor().to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let script = TempDir::new().unwrap();
        let envs = vec![
            ("USERPROFILE".into(), home.path().as_os_str().to_owned()),
            ("HOME".into(), home.path().as_os_str().to_owned()),
            ("PATH".into(), std::env::join_paths(paths).unwrap()),
            ("GEMINI_API_KEY".into(), "mock-gemini-key".into()),
            (
                "MOCK_SCRIPT".into(),
                script.path().join("script.txt").into_os_string(),
            ),
            (
                "RESEND_LAUNCH_LOG".into(),
                script.path().join("launch.log").into_os_string(),
            ),
        ];
        let scope = repo.path().join(".dev/pipeline/continuity");
        fs::create_dir_all(&scope).unwrap();
        Self {
            coordinator: scope.join("coordinator.json"),
            repo,
            _home: home,
            script,
            prompt,
            task: task_id,
            envs,
        }
    }

    /// Write the script lines and the receipt files they name.
    fn script(&self, lines: &[&str], receipts: &[(&str, String)]) {
        fs::write(self.script.path().join("script.txt"), lines.join("\n")).unwrap();
        for (name, body) in receipts {
            fs::write(self.script.path().join(name), body).unwrap();
        }
    }

    /// Persist a coordinator that resumes `phase`, with `next_action` replaced
    /// when one is given.
    fn persist_resume_state(&self, phase: &str, next_action: Option<NextAction>) {
        let prompt_hash = hash(&fs::read(&self.prompt).unwrap());
        let mut state = CoordinatorState::new_legacy("continuity", &prompt_hash, &self.task, phase);
        state.profile = ContinuationProfile::CodexStopV1;
        bind_fixture(&mut state, self.coordinator.parent().unwrap());
        state.revision = 1;
        state.retry.attempt = 0;
        state.retry.max_attempts = 3;
        state.next_action = next_action.unwrap_or(NextAction::ResumeTask {
            task_id: self.task.clone(),
            phase: phase.into(),
        });
        fs::write(
            &self.coordinator,
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    fn resume_phase(&self, phase: &str, extra: &[&str]) -> std::process::Output {
        self.resume_phase_with(phase, extra, &[])
    }

    fn resume_phase_with(
        &self,
        phase: &str,
        extra: &[&str],
        more: &[(&str, &std::ffi::OsStr)],
    ) -> std::process::Output {
        let mut args = vec!["--resume", "--task", &self.task, "--phase", phase];
        args.extend_from_slice(extra);
        let envs: Vec<(&str, &std::ffi::OsStr)> = self
            .envs
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_os_str()))
            .chain(more.iter().copied())
            .collect();
        run_with_env(self.repo.path(), &self.prompt, &args, &envs)
    }

    fn coordinator_state(&self) -> CoordinatorState {
        serde_json::from_slice(&fs::read(&self.coordinator).unwrap()).unwrap()
    }

    fn calls(&self) -> Option<usize> {
        fs::read_to_string(self.script.path().join("mock-calls.count"))
            .ok()
            .map(|text| text.trim().parse().unwrap())
    }

    fn launch_lines(&self) -> usize {
        fs::read_to_string(self.script.path().join("launch.log"))
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn task_dir(&self) -> PathBuf {
        self.coordinator.parent().unwrap().join(&self.task)
    }

    fn attempt_logs(&self) -> usize {
        fs::read_dir(self.task_dir())
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().ends_with(".log"))
                    .count()
            })
            .unwrap_or(0)
    }

    fn resend_archive_path(&self, kind: &str, phase: &str) -> PathBuf {
        self.task_dir().join(kind).join(phase).join("attempt-1")
    }

    fn resend_prompt_text(&self) -> String {
        fs::read_to_string(&self.prompt).unwrap()
    }
}

/// The records of one archive directory, ordered by `<seq>`.
fn resend_records(dir: &Path) -> Vec<(usize, serde_json::Value)> {
    let mut records: Vec<_> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let seq = name.strip_suffix(".record.json")?.parse().ok()?;
                    let value = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
                    Some((seq, value))
                })
                .collect()
        })
        .unwrap_or_default();
    records.sort_by_key(|(seq, _)| *seq);
    records
}

fn output_text(output: &std::process::Output) -> String {
    format!(
        "status {:?}\nstdout {}\nstderr {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A test result whose Verdict value is misspelled.
fn misspelled_verdict(task_id: &str) -> String {
    format!("### [{task_id}] 2026-09-29\nVerdict: MAYBE\nEvidence: the verdict is misspelled\n")
}

/// Three format failures in one driver call: two resends, then the stop.
fn format_resend_three_failures() -> (ResendRun, std::process::Output) {
    let run = ResendRun::new();
    run.script(
        &["receipt:bad.md"],
        &[("bad.md", misspelled_verdict(&run.task))],
    );
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    (run, output)
}

#[test]
fn format_resend_twice_then_stops_at_format_repair() {
    let (run, output) = format_resend_three_failures();
    let dir = run.resend_archive_path("format-resend", "test");
    let records = resend_records(&dir);
    assert_eq!(
        records.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        [1, 2],
        "{}",
        output_text(&output)
    );
    assert!(dir.join("1.payload").is_file());
    assert!(dir.join("2.payload").is_file());
    assert_eq!(run.calls(), Some(3));
    assert_eq!(
        run.coordinator_state().next_action,
        NextAction::Blocked {
            reason: "format-repair:test".into()
        }
    );
}

#[test]
fn format_resend_record_path_and_content() {
    let (run, output) = format_resend_three_failures();
    let dir = run.resend_archive_path("format-resend", "test");
    let records = resend_records(&dir);
    assert_eq!(records.len(), 2, "{}", output_text(&output));
    // The attempt log of each record names its dispatch, and the phase evidence
    // of that dispatch holds the bytes that the executor returned.
    let store = pipeline::report::EvidenceStore::open(&run.repo.path().join(".git")).unwrap();
    let mut phases = Vec::new();
    for entry in fs::read_dir(run.repo.path().join(".git/gal/evidence/v1")).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_type().unwrap().is_dir() {
            continue;
        }
        let run_id = entry.file_name().to_string_lossy().into_owned();
        for listed in store.list_page(&run_id, None, 256).unwrap().entries {
            let evidence = store.read(&run_id, &listed.record_id).unwrap();
            if evidence.source_kind == "phase" {
                phases.push(evidence);
            }
        }
    }
    let mut attempts = std::collections::BTreeSet::new();
    for (seq, record) in &records {
        assert_eq!(record["kind"], "format-resend");
        assert_eq!(record["task"], run.task.as_str());
        assert_eq!(record["phase"], "test");
        let payload = fs::read(dir.join(format!("{seq}.payload"))).unwrap();
        assert_eq!(record["payload_bytes"], payload.len());
        // Each resend claims a new coordinator attempt, a SHA-256 digest.
        let attempt = record["attempt_id"].as_str().unwrap();
        assert!(
            attempt.len() == 64 && attempt.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{record}"
        );
        assert!(attempts.insert(attempt.to_owned()), "{record}");
        let log = fs::read_to_string(
            record["attempt_log"]
                .as_str()
                .unwrap()
                .trim_start_matches("//?/"),
        )
        .unwrap();
        let dispatch_attempt = log
            .lines()
            .find_map(|line| line.strip_prefix("attempt_id:"))
            .map(str::trim)
            .unwrap();
        let phase = phases
            .iter()
            .find(|evidence| evidence.attempt_id.as_deref() == Some(dispatch_attempt))
            .unwrap_or_else(|| panic!("no phase evidence for {record}"));
        assert_eq!(
            phase.content["raw_content"].as_str().map(str::as_bytes),
            Some(payload.as_slice())
        );
    }
}

#[test]
fn format_resend_keeps_retry_and_redispatch_counts() {
    let (run, output) = format_resend_three_failures();
    let state = run.coordinator_state();
    assert_eq!(state.retry.attempt, 0, "{}", output_text(&output));
    assert!(!run.task_dir().join("executor-redispatch").exists());
    let prompt = run.resend_prompt_text();
    assert!(!prompt.contains("Retry Handoff"), "{prompt}");
    // The two resent sections are gone. Only the result that stopped remains.
    assert_eq!(
        prompt.matches(&format!("### [{}]", run.task)).count(),
        1,
        "{prompt}"
    );
}

#[test]
fn format_resend_starts_no_test_unit() {
    let run = ResendRun::new();
    run.script(
        &["receipt:bad.md", "pass"],
        &[("bad.md", misspelled_verdict(&run.task))],
    );
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    assert_eq!(
        resend_records(&run.resend_archive_path("format-resend", "test")).len(),
        1,
        "{}",
        output_text(&output)
    );
    // The first entry launches the one fixture case. The resend enters TEST
    // again and reuses that run, so the launch log keeps one line.
    assert_eq!(run.launch_lines(), 1, "{}", output_text(&output));
}

#[test]
fn format_resend_exhausted_rounds_stop_as_gal_defect() {
    let run = ResendRun::new();
    // A leading BOM needs one repair round on every call.
    run.script(
        &["receipt:bom.md"],
        &[(
            "bom.md",
            format!("\u{feff}{}", misspelled_verdict(&run.task)),
        )],
    );
    run.persist_resume_state(
        "test",
        Some(NextAction::Blocked {
            reason: "format-repair:test".into(),
        }),
    );
    let output = run.resume_phase(
        "test",
        &[
            "--format-repair-context",
            r#"{"invocation_id":"resend-fixture","round":2}"#,
        ],
    );
    assert_eq!(
        run.coordinator_state().next_action,
        NextAction::Blocked {
            reason: "format-repair-exhausted:test".into()
        },
        "{}",
        output_text(&output)
    );
    assert_eq!(run.coordinator_state().retry.attempt, 0);
}

#[test]
fn format_resend_dispatch_refusal_consumes_an_attempt() {
    let run = ResendRun::new();
    run.script(&["pass"], &[]);
    run.persist_resume_state("test", None);
    // The failing fixture unit makes the TEST entry refuse before any executor
    // starts.
    let output = run.resume_phase_with(
        "test",
        &[],
        &[("RESEND_FAIL_UNIT", std::ffi::OsStr::new("1"))],
    );
    assert!(
        resend_records(&run.resend_archive_path("format-resend", "test")).is_empty(),
        "{}",
        output_text(&output)
    );
    assert_eq!(run.attempt_logs(), 0, "{}", output_text(&output));
    assert_eq!(run.calls(), None);
    assert_eq!(
        run.coordinator_state().retry.attempt,
        1,
        "{}",
        output_text(&output)
    );
}

#[test]
fn format_resend_audit_phase_is_resent() {
    let run = ResendRun::new();
    let unmarked = format!(
        "### [{}] 2026-09-29\nVerdict: APPROVE\nEvidence: the review marker is missing\n",
        run.task
    );
    run.script(
        &["pass", "receipt:unmarked.md", "pass"],
        &[("unmarked.md", unmarked)],
    );
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    assert_eq!(
        resend_records(&run.resend_archive_path("format-resend", "audit")).len(),
        1,
        "{}",
        output_text(&output)
    );
    assert_eq!(run.calls(), Some(3));
    assert_eq!(run.coordinator_state().retry.attempt, 0);
}

#[test]
fn format_resend_audit_security_failure_without_marker_stops() {
    let run = ResendRun::new();
    let unmarked = format!(
        "### [{}] 2026-09-29\nVerdict: REJECT\nEvidence: Protected Path finding in plugins/gal-core/conventions/\n",
        run.task
    );
    run.script(
        &["pass", "receipt:unmarked.md"],
        &[("unmarked.md", unmarked)],
    );
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    assert_eq!(
        run.coordinator_state().next_action,
        NextAction::Blocked {
            reason: "security-or-protected-path-finding".into()
        },
        "{}",
        output_text(&output)
    );
    assert!(!run.task_dir().join("format-resend").exists());
    // One TEST call and one AUDIT call. The AUDIT result is not resent.
    assert_eq!(run.calls(), Some(2));
}

#[test]
fn format_resend_unknown_verdict_token_is_resent() {
    let run = ResendRun::new();
    run.script(
        &["receipt:bad.md", "pass"],
        &[("bad.md", misspelled_verdict(&run.task))],
    );
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    assert_eq!(
        resend_records(&run.resend_archive_path("format-resend", "test")).len(),
        1,
        "{}",
        output_text(&output)
    );
    assert_eq!(
        run.coordinator_state().retry.attempt,
        0,
        "{}",
        output_text(&output)
    );
}

#[test]
fn format_resend_fail_with_bad_evidence_stays_semantic() {
    let run = ResendRun::new();
    let failed = format!(
        "### [{}] 2026-09-29\nVerdict: FAIL\nEvidence: old receipt\nPipeline Evidence: {{\"schema_version\":\"unparseable\"}}\n",
        run.task
    );
    run.script(&["receipt:failed.md"], &[("failed.md", failed)]);
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    assert_eq!(
        run.coordinator_state().retry.attempt,
        1,
        "{}",
        output_text(&output)
    );
    assert!(!run.task_dir().join("format-resend").exists());
}

/// A host TEST result that every check accepts except the prompt writeback,
/// which rejects the unfenced heading.
fn host_unrenderable_receipt() -> String {
    format!(
        "{}## Stray heading\n",
        host_phase_receipt("test", "verdict: pass", "pass")
    )
}

fn host_resend_archive(f: &HostDriverFixture) -> PathBuf {
    f.coordinator
        .parent()
        .unwrap()
        .join(task(1))
        .join("format-resend/test/attempt-1")
}

#[test]
fn format_resend_host_placement_rejected_keeps_attempt_open() {
    let f = HostDriverFixture::open_phase_with_receipt("test", Some(host_unrenderable_receipt()));
    let before = fs::read(&f.coordinator).unwrap();
    let output = f.resume();
    assert!(!output.status.success(), "{}", output_text(&output));
    assert_eq!(
        resend_records(&host_resend_archive(&f)).len(),
        1,
        "{}",
        output_text(&output)
    );
    assert_eq!(before, fs::read(&f.coordinator).unwrap());
    let log = fs::read_to_string(&f.manifest.log_path).unwrap();
    assert!(
        log.lines().any(|line| line == "terminal_state:  started"),
        "{log}"
    );
    fs::write(
        f.manifest.receipt_path.as_ref().unwrap(),
        host_phase_receipt("test", "verdict: pass", "pass"),
    )
    .unwrap();
    let output = f.resume();
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(
        matches!(&f.state().next_action, NextAction::ResumeTask { phase, .. } if phase == "audit"),
        "{:?}",
        f.state().next_action
    );
}

#[test]
fn format_resend_host_third_rejection_stops_at_format_repair() {
    let f = HostDriverFixture::open_phase_with_receipt("test", Some(host_unrenderable_receipt()));
    for _ in 0..3 {
        let output = f.resume();
        assert!(!output.status.success(), "{}", output_text(&output));
        assert_refused_for(&output, "receipt payload contains an unfenced heading");
    }
    assert_eq!(resend_records(&host_resend_archive(&f)).len(), 2);
    let state = f.state();
    assert_eq!(
        state.next_action,
        NextAction::Blocked {
            reason: "format-repair:test".into()
        }
    );
    assert!(state.active_attempt.is_some());
    assert!(state.host_subagent.is_some());
}

#[test]
fn format_resend_host_unclassified_rejection_writes_no_record() {
    let f = HostDriverFixture::open_phase("test");
    // The host open already refuses a differential contract as a scope gap, so
    // the close sees no scope gap. A missing host session record is the
    // reachable unclassified rejection, and it is not a format failure.
    fs::remove_file(
        f.repo
            .path()
            .join("home/.codex/sessions/rollout-session-driver.jsonl"),
    )
    .unwrap();
    let before = fs::read(&f.coordinator).unwrap();
    let output = f.resume();
    assert!(!output.status.success(), "{}", output_text(&output));
    assert_refused_for(&output, "host session verification failed");
    assert!(!host_resend_archive(&f).exists());
    assert_eq!(before, fs::read(&f.coordinator).unwrap());
}

#[test]
fn format_resend_host_judged_format_failure_resumes_same_phase() {
    let f = HostDriverFixture::open_phase_with_receipt(
        "test",
        Some(format!(
            "### [{}] 2026-10-15\nverdict: pass\nevidence: Host work delivered.\nPipeline Evidence: {{\"schema_version\":\"unparseable\"}}\n",
            task(1)
        )),
    );
    let output = f.resume();
    assert_eq!(
        resend_records(&host_resend_archive(&f)).len(),
        1,
        "{}",
        output_text(&output)
    );
    assert_eq!(
        f.state().next_action,
        NextAction::ResumeTask {
            task_id: task(1),
            phase: "test".into()
        }
    );
}

/// Script an executor that exits before it writes any byte, then run TEST.
fn executor_redispatch_three_failures() -> (ResendRun, std::process::Output) {
    let run = ResendRun::new();
    run.script(&["exit"], &[]);
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    (run, output)
}

#[test]
fn executor_redispatch_twice_then_stops() {
    let (run, output) = executor_redispatch_three_failures();
    let records = resend_records(&run.resend_archive_path("executor-redispatch", "test"));
    assert_eq!(
        records.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        [1, 2],
        "{}",
        output_text(&output)
    );
    assert_eq!(run.calls(), Some(3));
    assert_eq!(run.coordinator_state().retry.attempt, 0);
    assert!(!run.task_dir().join("format-resend").exists());
    assert_eq!(
        run.coordinator_state().next_action,
        NextAction::Blocked {
            reason: "executor-failure:test".into()
        }
    );
}

#[test]
fn executor_redispatch_no_output_crash_counts_once() {
    let run = ResendRun::new();
    run.script(&["exit", "pass"], &[]);
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    let dir = run.resend_archive_path("executor-redispatch", "test");
    let records = resend_records(&dir);
    assert_eq!(records.len(), 1, "{}", output_text(&output));
    assert_eq!(records[0].1["payload_bytes"], 0);
    assert!(!dir.join("1.payload").exists());
}

/// A routed TEST coordinator whose attempt owner is gone.
fn dead_owner_run(bind: bool) -> ResendRun {
    let run = ResendRun::new();
    run.script(&["pass"], &[]);
    run.persist_resume_state("test", None);
    let mut state = run.coordinator_state();
    state.claim_attempt("dead-attempt".into()).unwrap();
    if bind {
        state.bind_process(999_999, None).unwrap();
    }
    fs::write(&run.coordinator, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    run
}

fn enter_dead_owner(run: &ResendRun) -> std::process::Output {
    let envs: Vec<(&str, &std::ffi::OsStr)> = run
        .envs
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_os_str()))
        .collect();
    run_with_env(run.repo.path(), &run.prompt, &[], &envs)
}

/// A terminal attempt log beside the coordinator.
fn write_terminal_log(run: &ResendRun, terminal_state: &str) {
    fs::write(
        run.coordinator.parent().unwrap().join("dead-attempt.log"),
        format!("attempt_id:       dead-attempt\nterminal_state:  {terminal_state}\n"),
    )
    .unwrap();
}

#[cfg(target_os = "windows")]
#[test]
fn executor_redispatch_entry_backfills_dead_owner_once() {
    let run = dead_owner_run(true);
    let before = fs::read(&run.coordinator).unwrap();
    let output = enter_dead_owner(&run);
    assert_eq!(output.status.code(), Some(0), "{}", output_text(&output));
    let dir = run.resend_archive_path("executor-redispatch", "test");
    let records = resend_records(&dir);
    assert_eq!(records.len(), 1, "{}", output_text(&output));
    assert_eq!(records[0].1["terminal_state"], "owner-dead");
    let state = run.coordinator_state();
    assert!(state.active_attempt.is_none());
    assert_eq!(
        state.last_verified_evidence.as_deref(),
        Some("executor-redispatch:owner-dead")
    );
    assert_eq!(run.calls(), None);
    fs::write(&run.coordinator, before).unwrap();
    enter_dead_owner(&run);
    assert_eq!(resend_records(&dir).len(), 1);
}

#[test]
fn executor_redispatch_entry_backfill_with_terminal_log() {
    let run = dead_owner_run(true);
    write_terminal_log(&run, "timeout");
    let output = enter_dead_owner(&run);
    assert_eq!(output.status.code(), Some(0), "{}", output_text(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("action=backfilled"));
    let records = resend_records(&run.resend_archive_path("executor-redispatch", "test"));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].1["terminal_state"], "timeout");
    assert!(run
        .coordinator_state()
        .last_verified_evidence
        .unwrap()
        .starts_with("attempt-log:"));

    let completed = dead_owner_run(true);
    write_terminal_log(&completed, "completed");
    let output = enter_dead_owner(&completed);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("action=attached"),
        "{}",
        output_text(&output)
    );
    assert!(
        resend_records(&completed.resend_archive_path("executor-redispatch", "test")).is_empty()
    );
}

#[test]
fn executor_redispatch_entry_is_refused_while_custody_is_held() {
    let run = dead_owner_run(true);
    fs::create_dir(run.coordinator.parent().unwrap().join(".operation-custody")).unwrap();
    let before = fs::read(&run.coordinator).unwrap();
    let output = enter_dead_owner(&run);
    assert_ne!(output.status.code(), Some(0));
    assert!(
        stderr_text(&output).contains("operation custody unavailable"),
        "{}",
        output_text(&output)
    );
    assert!(!run.task_dir().join("executor-redispatch").exists());
    assert_eq!(before, fs::read(&run.coordinator).unwrap());
}

#[test]
fn executor_redispatch_backfill_at_budget_persists_the_stop() {
    let run = dead_owner_run(true);
    write_terminal_log(&run, "timeout");
    let dir = run.resend_archive_path("executor-redispatch", "test");
    fs::create_dir_all(&dir).unwrap();
    for seq in 1..=2 {
        fs::write(
            dir.join(format!("{seq}.record.json")),
            format!("{{\"attempt_id\":\"earlier-{seq}\"}}"),
        )
        .unwrap();
    }
    let before = run.coordinator_state();
    let output = enter_dead_owner(&run);
    assert_ne!(output.status.code(), Some(0), "{}", output_text(&output));
    let state = run.coordinator_state();
    assert_eq!(
        state.next_action,
        NextAction::Blocked {
            reason: "executor-failure:test".into()
        },
        "{}",
        output_text(&output)
    );
    assert_eq!(state.task_id, before.task_id);
    assert_eq!(state.retry.attempt, before.retry.attempt);
    assert!(state.revision > before.revision);
}

#[test]
fn executor_redispatch_unknown_owner_is_never_backfilled() {
    let run = dead_owner_run(false);
    let output = enter_dead_owner(&run);
    assert_ne!(output.status.code(), Some(0));
    assert!(
        stderr_text(&output).contains("attempt-owner-unknown"),
        "{}",
        output_text(&output)
    );
    assert!(!run.task_dir().join("executor-redispatch").exists());
}

#[test]
fn executor_redispatch_format_record_blocks_backfill() {
    let run = dead_owner_run(true);
    write_terminal_log(&run, "timeout");
    let dir = run.resend_archive_path("format-resend", "test");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("1.record.json"),
        "{\"attempt_id\":\"dead-attempt\"}",
    )
    .unwrap();
    let output = enter_dead_owner(&run);
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("attempt=dead-attempt ownership=dead action=attached"),
        "{}",
        output_text(&output)
    );
    assert!(!run.task_dir().join("executor-redispatch").exists());
}

#[test]
fn executor_redispatch_route_unresolvable_stops_at_once() {
    let run = ResendRun::new();
    run.script(&["pass"], &[]);
    fs::write(
        run._home.path().join(".gal/config/config.json"),
        r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
    )
    .unwrap();
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    assert_eq!(run.calls(), None, "{}", output_text(&output));
    assert_eq!(run.attempt_logs(), 0);
    let state = run.coordinator_state();
    assert_eq!(
        state.next_action,
        NextAction::Blocked {
            reason: "executor-failure:test".into()
        },
        "{}",
        output_text(&output)
    );
    let failure = state.retry.last_failure.unwrap_or_default();
    assert!(
        failure.starts_with("route-unresolvable:TESTER:no-routing"),
        "{failure}"
    );
}

#[test]
fn executor_redispatch_unfinished_result_never_writes_verdict_pass() {
    let run = ResendRun::new();
    run.script(
        &["fail-after:pass.md"],
        &[(
            "pass.md",
            format!(
                "### [{}] 2026-09-29\nVerdict: PASS\nEvidence: test passed\n",
                run.task
            ),
        )],
    );
    run.persist_resume_state("test", None);
    let output = run.resume_phase("test", &[]);
    let evidence = run
        .coordinator_state()
        .last_verified_evidence
        .unwrap_or_default();
    assert!(
        !evidence.contains("verdict:pass"),
        "{evidence}\n{}",
        output_text(&output)
    );
    assert_eq!(evidence, "test-dispatch:Error;verdict:fail");
    assert_eq!(
        run.coordinator_state().next_action,
        NextAction::Blocked {
            reason: "executor-failure:test".into()
        }
    );
}

#[test]
fn executor_redispatch_workdir_states_keep_the_boundary_route() {
    let run = ResendRun::new();
    run.script(&["pass"], &[]);
    run.persist_resume_state("test", None);
    let touched = run.repo.path().join("unauthorized.txt");
    let output = run.resume_phase_with("test", &[], &[("MOCK_TOUCH_FILE", touched.as_os_str())]);
    assert!(touched.exists(), "{}", output_text(&output));
    assert!(!run.task_dir().join("executor-redispatch").exists());
    // The TEST phase runs no boundary check. A changed workdir goes to the
    // failed-verdict route, not to the executor redispatch.
    assert!(
        output_text(&output).contains("state=workdir-changed"),
        "{}",
        output_text(&output)
    );
    let state: CoordinatorState = serde_json::from_slice(
        &fs::read(run.task_dir().parent().unwrap().join("coordinator.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        state.retry.last_failure.as_deref(),
        Some("test-verdict-failed")
    );
}

#[test]
fn executor_redispatch_fix_reuses_authority() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) = open_fix_fixture_with_map(&task_id, true);
    let home = TempDir::new().unwrap();
    let cfg_dir = home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
    )
    .unwrap();
    let script = TempDir::new().unwrap();
    let script_file = script.path().join("script.txt");
    fs::write(&script_file, "exit\npass").unwrap();
    let mut paths = vec![ensure_fixture_executor().to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    let envs: [(&str, &std::ffi::OsStr); 5] = [
        ("USERPROFILE", home.path().as_os_str()),
        ("HOME", home.path().as_os_str()),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", std::ffi::OsStr::new("mock-gemini-key")),
        ("MOCK_SCRIPT", script_file.as_os_str()),
    ];
    let args = ["--resume", "--task", task_id.as_str(), "--phase", "fix"];
    let output = run_with_env(repo.path(), &prompt, &args, &envs);
    assert!(
        !stderr_text(&output).contains("fix-mode replay refused"),
        "{}",
        output_text(&output)
    );
    let dir = coordinator_path
        .parent()
        .unwrap()
        .join(&task_id)
        .join("executor-redispatch/fix/attempt-1");
    let records = resend_records(&dir);
    assert_eq!(records.len(), 1, "{}", output_text(&output));
    assert_eq!(
        records[0].1["fix_fingerprint"].as_str().map(str::len),
        Some(64),
        "{}",
        records[0].1
    );
    assert!(dir.join("1.released").is_file());
    assert_eq!(
        fs::read_to_string(script.path().join("mock-calls.count")).unwrap(),
        "2"
    );
}

/// A fix fixture whose first dispatch passes, so its authority is recorded.
struct SpentFix {
    repo: TempDir,
    prompt: PathBuf,
    coordinator: PathBuf,
    home: TempDir,
    path_value: std::ffi::OsString,
    task: String,
}

impl SpentFix {
    fn run_once() -> Self {
        let task_id = task(1);
        let (repo, prompt, coordinator) = open_fix_fixture_with_map(&task_id, true);
        let home = TempDir::new().unwrap();
        let cfg_dir = home.path().join(".gal/config");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
        )
        .unwrap();
        let mut paths = vec![ensure_fixture_executor().to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let fix = Self {
            repo,
            prompt,
            coordinator,
            home,
            path_value: std::env::join_paths(paths).unwrap(),
            task: task_id,
        };
        let output = fix.run_spent_fix(&["--resume", "--task", &fix.task, "--phase", "fix"]);
        assert_eq!(output.status.code(), Some(0), "{}", output_text(&output));
        fix
    }

    fn run_spent_fix(&self, args: &[&str]) -> std::process::Output {
        let envs: [(&str, &std::ffi::OsStr); 4] = [
            ("USERPROFILE", self.home.path().as_os_str()),
            ("HOME", self.home.path().as_os_str()),
            ("PATH", &self.path_value),
            ("GEMINI_API_KEY", std::ffi::OsStr::new("mock-gemini-key")),
        ];
        run_with_env(self.repo.path(), &self.prompt, args, &envs)
    }

    fn spent_fix_state(&self) -> CoordinatorState {
        serde_json::from_slice(&fs::read(&self.coordinator).unwrap()).unwrap()
    }

    fn resume_again(&self) -> std::process::Output {
        let mut state = self.spent_fix_state();
        state.phase = "fix".into();
        state.active_attempt = None;
        state.next_action = NextAction::ResumeTask {
            task_id: self.task.clone(),
            phase: "fix".into(),
        };
        fs::write(
            &self.coordinator,
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
        self.run_spent_fix(&["--resume", "--task", &self.task, "--phase", "fix"])
    }
}

#[test]
fn executor_redispatch_fix_replay_is_still_refused() {
    let fix = SpentFix::run_once();
    let replay = fix.resume_again();
    assert!(
        stderr_text(&replay).contains("fix-mode replay refused"),
        "{}",
        output_text(&replay)
    );
    // A record file in the archive releases nothing on a direct command.
    let dir = fix
        .coordinator
        .parent()
        .unwrap()
        .join(&fix.task)
        .join("executor-redispatch/fix/attempt-1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("1.record.json"), "{\"attempt_id\":\"planted\"}").unwrap();
    let direct = common::gal_command!("pipeline")
        .current_dir(fix.repo.path())
        .env("HOME", fix.home.path())
        .env("USERPROFILE", fix.home.path())
        .env("PATH", &fix.path_value)
        .env("GEMINI_API_KEY", "mock-gemini-key")
        .arg(&fix.prompt)
        .args(["--phase", "implement", "--fix", "--task", fix.task.as_str()])
        .output()
        .unwrap();
    assert_ne!(direct.status.code(), Some(0));
    assert!(
        stderr_text(&direct).contains("fix-mode replay refused"),
        "{}",
        output_text(&direct)
    );
}

#[test]
fn executor_redispatch_dispatch_refusal_still_increments() {
    let fix = SpentFix::run_once();
    let before = fix.spent_fix_state().retry.attempt;
    let replay = fix.resume_again();
    assert_ne!(replay.status.code(), Some(0));
    assert_refused_for(&replay, "fix-mode replay refused");
    assert_eq!(
        fix.spent_fix_state().retry.attempt,
        before + 1,
        "{}",
        output_text(&replay)
    );
}

#[test]
fn executor_redispatch_host_placement_binding_mismatch_keeps_attempt_open() {
    // Version 2 evidence binds a criterion receipt to its dispatch. The prompt
    // digest of this receipt names another dispatch.
    let receipt = host_phase_receipt("test", "verdict: pass", "pass")
        .replace("\"schema_version\":1", "\"schema_version\":2")
        .replace(
            "\"findings\":[]}]",
            "\"findings\":[],\"criterion_results\":[]}]",
        );
    let f = HostDriverFixture::open_phase_with_receipt("test", Some(receipt));
    // The phase binding of the open attempt, which the placement check reads.
    let content = serde_json::json!({"run_id": f.manifest.run_id, "task": task(1),
        "phase": "test", "attempt": f.manifest.attempt_id,
        "prompt_sha256": hash(&fs::read(&f.prompt).unwrap()),
        "head_sha": git_head(f.repo.path()), "membership": null, "snapshots": {}});
    pipeline::report::EvidenceStore::open(&f.repo.path().join(".git"))
        .unwrap()
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: format!("phase-binding-{}", f.manifest.attempt_id),
            operation_id: f.manifest.attempt_id.clone(),
            run_id: f.manifest.run_id.clone(),
            plan_generation: None,
            task_id: Some(task(1)),
            attempt_id: Some(f.manifest.attempt_id.clone()),
            parent_attempt_id: None,
            phase: "test".into(),
            source_kind: "phase-binding".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    let before = fs::read(&f.coordinator).unwrap();
    let task_dir = f.coordinator.parent().unwrap().join(task(1));
    let dir = task_dir.join("executor-redispatch/test/attempt-1");
    let output = f.resume();
    assert!(!output.status.success(), "{}", output_text(&output));
    assert_refused_for(&output, "criterion receipt dispatch binding mismatch");
    assert_eq!(resend_records(&dir).len(), 1, "{}", output_text(&output));
    assert!(!task_dir.join("format-resend").exists());
    assert_eq!(before, fs::read(&f.coordinator).unwrap());
    for _ in 0..2 {
        let output = f.resume();
        assert!(!output.status.success(), "{}", output_text(&output));
        assert_refused_for(&output, "criterion receipt dispatch binding mismatch");
    }
    assert_eq!(resend_records(&dir).len(), 2);
    assert_eq!(
        f.state().next_action,
        NextAction::Blocked {
            reason: "executor-failure:test".into()
        }
    );
}

#[test]
fn executor_redispatch_host_invalid_route_stops_at_once() {
    let run = ResendRun::new();
    run.script(&["pass"], &[]);
    fs::write(
        run._home.path().join(".gal/config/config.json"),
        r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"TESTER":{"executor":"unknown-executor"},"CODER":{"executor":"agy"}}}}"#,
    )
    .unwrap();
    run.persist_resume_state("test", None);
    fs::create_dir_all(run.task_dir()).unwrap();
    fs::write(
        run.task_dir().join("accepted-implement.log.md"),
        format!("GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-01T00:00:00.000Z\nphase: implement\ntask_id: {}\nterminal_state: completed\nexecutor: host-subagent\ntier: standard\n", run.task),
    )
    .unwrap();
    let mut state = run.coordinator_state();
    state.pinned_host = Some("codex".into());
    state.pinned_mode = Some("host-subagent".into());
    state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
        version: 1,
        run_id: "run-invalid-route".into(),
        canonical_worktree: "worktree".into(),
        plan_scope: "continuity".into(),
        host_session: None,
        host_window: None,
    });
    fs::write(
        run.coordinator.parent().unwrap().join("preflight.receipt.md"),
        format!(
            "host: codex\ndispatch_mode: host-subagent\nrun_id: run-invalid-route\nexecution_binding_sha256: {}\noverall: pass\n",
            state.execution_binding.as_ref().unwrap().digest().unwrap()
        ),
    )
    .unwrap();
    fs::write(&run.coordinator, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let output = run.resume_phase("test", &[]);
    let state = run.coordinator_state();
    assert_eq!(
        state.next_action,
        NextAction::Blocked {
            reason: "executor-failure:test".into()
        },
        "{}",
        output_text(&output)
    );
    assert!(state.active_attempt.is_none());
    assert!(state.checkpoint.is_none());
    assert!(
        !run.task_dir().join("host-attempts").exists() || {
            fs::read_dir(run.task_dir().join("host-attempts"))
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".json"))
        }
    );
    let failure = state.retry.last_failure.unwrap_or_default();
    assert!(failure.contains("routing-invalid"), "{failure}");
}

/// Opens a pipeline operation for the guarded fixture run, as preflight records it.
fn seed_guarded_operation(repo: &Path, operation: &str) {
    let store = pipeline::report::EvidenceStore::open(&repo.join(".git")).unwrap();
    let entry = format!("entry-{}", operation.strip_prefix("op-").unwrap());
    for (run_id, event_id) in [
        (entry, operation.to_owned()),
        ("guarded-run".to_owned(), format!("pipeline-{operation}")),
    ] {
        let content = serde_json::json!({"run_id":"guarded-run"});
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id,
                operation_id: operation.into(),
                run_id,
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "pipeline".into(),
                source_kind: "operation-begin".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: hash(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    }
}

fn guarded_operation_end(repo: &Path, operation: &str) -> Option<(String, Option<String>)> {
    let entry = format!("entry-{}", operation.strip_prefix("op-").unwrap());
    let record = pipeline::report::EvidenceStore::open(&repo.join(".git"))
        .unwrap()
        .read(&entry, &format!("{operation}-end"))
        .ok()?;
    Some((
        record.content["status"].as_str().unwrap().to_owned(),
        record.content["reason"].as_str().map(str::to_owned),
    ))
}

#[test]
fn pipeline_terminal_guarded() {
    let task_id = task(1);
    let (repo, prompt, coordinator_path) = open_fix_fixture_with_map(&task_id, true);
    let root = repo.path().join(".dev/pipeline/continuity");
    fs::write(
        root.join("preflight.receipt.md"),
        "host: none\ndispatch_mode: routed\nrun_id: guarded-run\n",
    )
    .unwrap();
    let mut bound: serde_json::Value =
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap();
    bound["accounting_run"] = serde_json::json!({
        "version":1, "run_id":"guarded-run",
        "canonical_worktree":fs::canonicalize(repo.path()).unwrap(),
        "plan_scope":"continuity", "host_session":null, "host_window":null
    });
    fs::write(
        &coordinator_path,
        serde_json::to_vec_pretty(&bound).unwrap(),
    )
    .unwrap();
    let first = "op-00000000000000b1";
    seed_guarded_operation(repo.path(), first);

    let user_home = TempDir::new().unwrap();
    let cfg_dir = user_home.path().join(".gal/config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
    )
    .unwrap();
    let mut paths = vec![ensure_fixture_executor().to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    let home = user_home.path().as_os_str();
    let envs: [(&str, &std::ffi::OsStr); 5] = [
        ("USERPROFILE", home),
        ("HOME", home),
        ("PATH", &new_path),
        ("GEMINI_API_KEY", std::ffi::OsStr::new("mock-gemini-key")),
        ("MOCK_EXIT_FAILURE", std::ffi::OsStr::new("1")),
    ];
    let resume = |phase: &str| {
        run_with_env(
            repo.path(),
            &prompt,
            &["--resume", "--task", &task_id, "--phase", phase],
            &envs,
        )
    };
    let read_state = || -> CoordinatorState {
        serde_json::from_slice(&fs::read(&coordinator_path).unwrap()).unwrap()
    };
    let set_action = |action: NextAction, attempt: u32| {
        let mut state = read_state();
        state.next_action = action;
        state.retry.attempt = attempt;
        state.retry.max_attempts = 3;
        fs::write(
            &coordinator_path,
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    };
    let resume_fix = || NextAction::ResumeTask {
        task_id: task_id.clone(),
        phase: "fix".into(),
    };

    // Await, Retry, checkpoints, unlisted reasons, and a bare nonzero exit keep it open.
    for action in [
        NextAction::AwaitOrchestrator {
            checkpoint_id: "checkpoint".into(),
        },
        NextAction::RetryTask {
            task_id: task_id.clone(),
            phase: "test".into(),
            attempt: 2,
        },
        NextAction::Blocked {
            reason: "entry-latch-pending".into(),
        },
        NextAction::Blocked {
            reason: "format-repair:test".into(),
        },
        NextAction::Blocked {
            reason: "unlisted".into(),
        },
        resume_fix(),
    ] {
        set_action(action.clone(), 0);
        assert_refused_for(&resume("test"), "Task Final Commit is missing");
        assert_eq!(
            guarded_operation_end(repo.path(), first),
            None,
            "{action:?}"
        );
    }

    // The retry ceiling is a terminal stop.
    set_action(resume_fix(), 3);
    let output = resume("fix");
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("terminal_operation_id: {first}")),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ceiling = Some(("stopped".to_owned(), Some("retry-ceiling".to_owned())));
    assert_eq!(guarded_operation_end(repo.path(), first), ceiling);

    // A refused invocation after the stop opens no operation.
    set_action(resume_fix(), 0);
    let output = resume("unhandled");
    assert!(!output.status.success());
    assert_refused_for(&output, "unsupported guarded phase 'unhandled'");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("operation_id: "));

    // Resuming opens a new operation, which the executor failure stops.
    let output = resume("fix");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let second = stdout
        .lines()
        .find_map(|line| line.strip_prefix("operation_id: "))
        .unwrap_or_else(|| panic!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr)));
    assert_ne!(second, first);
    assert_eq!(
        guarded_operation_end(repo.path(), second),
        Some(("stopped".to_owned(), Some("gal-defect".to_owned())))
    );
    assert_eq!(guarded_operation_end(repo.path(), first), ceiling);

    // Completion ends the open operation, and a completed run opens no other.
    let third = "op-00000000000000b3";
    seed_guarded_operation(repo.path(), third);
    set_action(NextAction::Complete, 0);
    let enter = || run_with_env(repo.path(), &prompt, &[], &envs);
    enter();
    assert_eq!(
        guarded_operation_end(repo.path(), third),
        Some(("completed".to_owned(), None))
    );
    let output = enter();
    assert!(!String::from_utf8_lossy(&output.stdout).contains("operation_id: "));

    guarded_goal_ends_operation_once();
}

/// A guarded run ends on the verified goal decision, and archive then finds no open writer.
fn guarded_goal_ends_operation_once() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    fs::write(repo.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-q", "-m", "base"]);
    let head = git(&["rev-parse", "HEAD"]);
    let task_id = task(1);
    let plans = repo.path().join(".dev/plans");
    fs::create_dir_all(&plans).unwrap();
    let prompt = plans.join("goal.prompt.md");
    fs::write(
        &prompt,
        format!("# fixture\n\n## Tasks\n- [x] {task_id} work *({head})*\n\n## Status\nCurrent Task: —\n"),
    )
    .unwrap();
    fs::write(plans.join("goal.md"), "# goal\n").unwrap();
    fs::write(repo.path().join(".dev/mistake-register.md"), "# Mistakes\n").unwrap();
    let root = repo.path().join(".dev/pipeline/goal");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("goal-verification.receipt.md"),
        format!(
            "prompt_path: {}\nprompt_sha256: {}\nhead: {head}\nverdict: VERIFIED\nchecked_tasks: {task_id}\nmust_have_1: cargo test passed\ncommand: cargo test\n",
            fs::canonicalize(&prompt).unwrap().display(),
            hash(&fs::read(&prompt).unwrap()),
        ),
    )
    .unwrap();
    fs::write(
        root.join("preflight.receipt.md"),
        "host: codex\ndispatch_mode: routed\nrun_id: guarded-run\n",
    )
    .unwrap();
    let mut state = CoordinatorState::new_legacy("goal", "prompt", &task_id, "audit");
    bind_fixture(&mut state, repo.path());
    state
        .activate_codex_stop_v1("activation-digest".into())
        .unwrap();
    let mut coordinator = serde_json::to_value(&state).unwrap();
    coordinator["accounting_run"] = serde_json::json!({
        "version":1, "run_id":"guarded-run",
        "canonical_worktree":fs::canonicalize(repo.path()).unwrap(),
        "plan_scope":"goal", "host_session":null, "host_window":null
    });
    fs::write(root.join("coordinator.json"), coordinator.to_string()).unwrap();
    let operation = "op-00000000000000b4";
    seed_guarded_operation(repo.path(), operation);

    let gal = |args: &[&str]| {
        common::gal_command!(args[0])
            .current_dir(repo.path())
            .args(&args[1..])
            .output()
            .unwrap()
    };
    let worktree = repo.path().to_str().unwrap();
    let archive = || {
        gal(&[
            "finalize-check",
            ".dev/plans/goal.prompt.md",
            "--archive",
            "--run",
            "guarded-run",
            "--source-worktree",
            worktree,
            "--boundary",
            "pipeline-clean",
        ])
    };
    let refusal = archive();
    assert!(!refusal.status.success());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("active writer"));

    let receipt = root.join("pipeline-handback-check.receipt.md");
    let handback = || {
        gal(&[
            "pipeline-handback-check",
            prompt.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
        ])
    };
    let output = handback();
    let text = fs::read_to_string(&receipt).unwrap_or_default();
    assert!(
        text.contains("decision: goal-verified"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains(&format!("terminal_operation_id: {operation}")));
    let ended = guarded_operation_end(repo.path(), operation);
    assert_eq!(ended, Some(("completed".to_owned(), None)));
    let output = handback();
    assert!(!String::from_utf8_lossy(&output.stdout).contains("terminal_operation_id: "));
    assert_eq!(guarded_operation_end(repo.path(), operation), ended);

    // The writer check runs before the source collection, so a later refusal proves it passed.
    let output = archive();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("active writer"), "{stderr}");
    assert!(
        output.status.success() || stderr.contains("orchestrator-receipt.json"),
        "{stderr}"
    );
}

#[test]
fn report_terminal_retired_run_keeps_documentation_state_and_preflight_starts_anew() {
    let (repo, prompt, task) = documentation_fixture();
    let root = repo.path().join(".dev/pipeline/documentation");
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state = fs::read(root.join("documentation-state.json")).unwrap();
    let action = fs::read(root.join("documentation-action.json")).unwrap();
    let receipt = documentation_receipt(repo.path(), 0);
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    let content = serde_json::json!({"run_id":"documentation-run"});
    pipeline::report::EvidenceStore::open(&repo.path().join(".git"))
        .unwrap()
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "pipeline-terminal".into(),
            operation_id: "fixture".into(),
            run_id: "documentation-run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "pipeline-terminal".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    let output = documentation_test_entry(repo.path(), &prompt, &task);
    assert!(!output.status.success());
    assert_refused_for(&output, "pipeline run is retired");
    assert_eq!(
        fs::read(root.join("documentation-state.json")).unwrap(),
        state
    );
    assert_eq!(
        fs::read(root.join("documentation-action.json")).unwrap(),
        action
    );
    assert!(!root
        .join(&task)
        .join("documentation-accepted.json")
        .exists());

    let path = root.join("preflight.receipt.md");
    let output = common::gal_command!("pipeline-preflight")
        .current_dir(repo.path())
        .env("HOME", repo.path().join("home"))
        .env("USERPROFILE", repo.path().join("home"))
        .args([
            prompt.to_str().unwrap(),
            "--receipt",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let runs: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("run_id: "))
        .collect();
    assert_eq!(
        runs.len(),
        1,
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(runs[0], "documentation-run");
}

#[test]
fn report_entry_repair_links_the_refusal_chain_to_the_run() {
    let (repo, prompt, _task) = documentation_fixture();
    let ready = fs::read_to_string(&prompt).unwrap();
    // The check command would leave a Git setting behind if anything ran it.
    let marker = "`git config --local fixture.ran yes`";
    let ready = ready.replace(
        "## Status",
        &format!("## Preconditions\n\n| ID | Requirement | Check command | Expected result | How to satisfy |\n| --- | --- | --- | --- | --- |\n| PC-01 | Setting | {marker} | exit 0 | Retry |\n\n## Status"),
    );
    let blocked = ready.replace("## Test Plan", "## Notes");
    fs::write(&prompt, &blocked).unwrap();
    let root = repo.path().join(".dev/pipeline/documentation");
    let receipt = root.join("preflight.receipt.md");
    // This chain starts unbound, so the receipt that pins the fixture run goes away.
    fs::remove_file(&receipt).unwrap();
    let evidence_entries = || -> std::collections::BTreeSet<String> {
        fs::read_dir(repo.path().join(".git/gal/evidence/v1"))
            .unwrap()
            .map(|item| item.unwrap())
            .filter(|item| item.file_type().unwrap().is_dir())
            .map(|item| item.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let existing = evidence_entries();
    let preflight = |target: &Path, extra: &[&str]| {
        let output = common::gal_command!("pipeline-preflight")
            .current_dir(repo.path())
            .env("HOME", repo.path().join("home"))
            .env("USERPROFILE", repo.path().join("home"))
            .args([target.to_str().unwrap()])
            .args(extra)
            .output()
            .unwrap();
        let id = String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("entry_operation_id: "))
            .map(str::to_owned);
        (output, id)
    };
    let evidence = repo.path().join("home/refusal.json");
    fs::create_dir_all(evidence.parent().unwrap()).unwrap();
    let mut observed = serde_json::json!({
        "schema_version": 1,
        "prompt_sha256": hash(blocked.as_bytes()),
        "worktree": repo.path(),
        "plan_scope": "documentation",
        "reason": "PC-01 is unmet",
        "rows": [{"id":"PC-01","command":marker,"expected":"exit 0","status":"observed","exit_status":1,"stdout":"","stderr":"denied"}]
    });
    fs::write(&evidence, serde_json::to_vec(&observed).unwrap()).unwrap();
    let refusal = ["--precondition-refusal", evidence.to_str().unwrap()];

    let (output, precondition) = preflight(&prompt, &refusal);
    assert!(!output.status.success());
    let precondition = precondition.expect("a recorded refusal prints its id");
    assert!(!receipt.exists());
    let store = pipeline::report::EvidenceStore::open(&repo.path().join(".git")).unwrap();
    let entry = |operation: &str| format!("entry-{}", operation.strip_prefix("op-").unwrap());
    let recorded = store
        .read(
            &entry(&precondition),
            &format!("{precondition}-preflight-entry"),
        )
        .unwrap();
    assert_eq!(recorded.content["kind"], "precondition-refusal");
    assert_eq!(recorded.content["evidence"], observed);
    // No run and no association appear: every new evidence directory belongs to an entry.
    for name in evidence_entries().difference(&existing) {
        assert!(
            name.starts_with("entry-") && !name.starts_with("entry-scope-"),
            "{name}"
        );
    }
    observed["rows"][0]["command"] = serde_json::json!("`git status`");
    fs::write(&evidence, serde_json::to_vec(&observed).unwrap()).unwrap();
    let (output, rejected) = preflight(&prompt, &refusal);
    assert!(rejected.is_none());
    assert_refused_for(&output, "precondition refusal rejected");

    let (output, first) = preflight(&prompt, &[]);
    assert!(!output.status.success());
    let first = first.expect("a refused preflight prints its id");
    let chain = ["--entry-operation", first.as_str()];
    let (output, second) = preflight(&prompt, &chain);
    assert!(!output.status.success());
    let second = second.expect("a refused attempt prints its id");
    let before = fs::read(&receipt).unwrap();

    let unknown = ["--entry-operation", "op-0000000000000000"];
    let (output, id) = preflight(&prompt, &unknown);
    assert!(id.is_none());
    assert_refused_for(&output, "has no recorded preflight entry");
    let other = prompt.with_file_name("other.prompt.md");
    fs::write(&other, &ready).unwrap();
    let (output, id) = preflight(&other, &chain);
    assert!(id.is_none());
    assert_refused_for(&output, "another worktree or plan scope");
    assert!(!repo.path().join(".dev/pipeline/other").exists());
    let content = serde_json::json!({});
    store
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "pipeline-terminal".into(),
            operation_id: precondition.clone(),
            run_id: entry(&precondition),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "pipeline-terminal".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    fs::write(&prompt, &ready).unwrap();
    let (output, id) = preflight(&prompt, &["--entry-operation", &precondition]);
    assert!(id.is_none());
    assert_refused_for(&output, "is closed");
    assert_eq!(fs::read(&receipt).unwrap(), before);

    let (output, repair) = preflight(&prompt, &chain);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let repair = repair.expect("a passing attempt prints its id");
    let text = fs::read_to_string(&receipt).unwrap();
    let run = text
        .lines()
        .find_map(|line| line.strip_prefix("run_id: "))
        .unwrap();
    let linked = store.read(run, &format!("{first}-entry-chain")).unwrap();
    assert_eq!(
        linked.content["members"],
        serde_json::json!([first, second, repair])
    );
    for (root, why) in [(&first, "already bound"), (&second, "not the root")] {
        let (output, id) = preflight(&prompt, &["--entry-operation", root]);
        assert!(id.is_none());
        assert_refused_for(&output, why);
    }
    assert_eq!(fs::read_to_string(&receipt).unwrap(), text);
    let ran = Command::new("git")
        .current_dir(repo.path())
        .args(["config", "--local", "--get", "fixture.ran"])
        .output()
        .unwrap();
    assert!(!ran.status.success());
}

/// A guarded run at `goal` with the receipt, association and coordinator that a handback check
/// ends. A run that is not `complete` has one open task.
fn lifecycle_goal_fixture(complete: bool) -> (TempDir, PathBuf) {
    let repo = TempDir::new().unwrap();
    lifecycle_base_commit(repo.path());
    let prompt = lifecycle_goal_scope(repo.path(), &repo.path().join(".git"), complete);
    (repo, prompt)
}

/// A repository on `main` with the ignore rules of a pipeline run.
fn lifecycle_base_commit(root: &Path) {
    init_git_repo(root);
    fs::write(root.join(".gitignore"), ".dev/pipeline/\n.dev/reports/\n").unwrap();
    lifecycle_git(root, &["add", ".gitignore"]);
    lifecycle_git(root, &["commit", "-q", "-m", "base"]);
    lifecycle_git(root, &["branch", "-M", "main"]);
}

fn lifecycle_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Writes the `goal` plan, scope files and association of one guarded run at `worktree`, and
/// returns the prompt path. `common` is the Git common directory.
fn lifecycle_goal_scope(worktree: &Path, common: &Path, complete: bool) -> PathBuf {
    let head = lifecycle_git(worktree, &["rev-parse", "HEAD"]);
    let task_id = fixture_task_id();
    let plans = worktree.join(".dev/plans");
    fs::create_dir_all(&plans).unwrap();
    let prompt = plans.join("goal.prompt.md");
    let tasks = if complete {
        format!("- [x] {task_id} work *({head})*\n\n## Status\nCurrent Task: —\n")
    } else {
        format!("- [ ] {task_id} work\n\n## Status\nCurrent Task: {task_id}\nTest Retry Count: 0\n")
    };
    fs::write(&prompt, format!("# fixture\n\n## Tasks\n{tasks}")).unwrap();
    fs::write(plans.join("goal.md"), "# goal\n").unwrap();
    fs::write(worktree.join(".dev/mistake-register.md"), "# Mistakes\n").unwrap();
    let root = worktree.join(".dev/pipeline/goal");
    fs::create_dir_all(&root).unwrap();
    if complete {
        fs::write(
            root.join("goal-verification.receipt.md"),
            format!(
                "prompt_path: {}\nprompt_sha256: {}\nhead: {head}\nverdict: VERIFIED\nchecked_tasks: {task_id}\nmust_have_1: cargo test passed\ncommand: cargo test\n",
                fs::canonicalize(&prompt).unwrap().display(),
                hash(&fs::read(&prompt).unwrap()),
            ),
        )
        .unwrap();
    }
    let mut state = CoordinatorState::new_legacy("goal", "prompt", &task_id, "audit");
    let digest = bind_fixture(&mut state, worktree);
    state
        .activate_codex_stop_v1("activation-digest".into())
        .unwrap();
    let binding = state.execution_binding.clone().unwrap();
    let mut coordinator = serde_json::to_value(&state).unwrap();
    coordinator["accounting_run"] = serde_json::json!({
        "version":1, "run_id":"guarded-run",
        "canonical_worktree":fs::canonicalize(worktree).unwrap(),
        "plan_scope":"goal", "host_session":null, "host_window":null
    });
    fs::write(root.join("coordinator.json"), coordinator.to_string()).unwrap();
    let coordinator_path = fs::canonicalize(root.join("coordinator.json"))
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(
        root.join("preflight.receipt.md"),
        format!(
            "host: codex\ndispatch_mode: routed\nbinding_scope: coordinator:goal\nexecution_binding_sha256: {digest}\nexecutable_path: {}\nexecutable_sha256: {}\nplan_scope: goal\ncoordinator_path: {coordinator_path}\nrun_id: guarded-run\n",
            binding.executable_path, binding.executable_sha256,
        ),
    )
    .unwrap();
    let scope = fs::canonicalize(&root).unwrap();
    let location = hash(scope.to_string_lossy().as_bytes());
    let content = serde_json::json!({"run_id":"guarded-run"});
    pipeline::report::EvidenceStore::open(common)
        .unwrap()
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "run-association".into(),
            operation_id: "op-00000000000000c2".into(),
            run_id: format!("entry-scope-{}", &location[..24]),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "run-association".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    prompt
}

fn lifecycle_handback(
    repo: &Path,
    prompt: &Path,
    extra: &[&str],
) -> (std::process::Output, PathBuf) {
    let receipt = repo.join(".dev/pipeline/goal/pipeline-handback-check.receipt.md");
    let output = common::gal_command!("pipeline-handback-check")
        .current_dir(repo)
        .args([
            prompt.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
        ])
        .args(extra)
        .output()
        .unwrap();
    (output, receipt)
}

fn lifecycle_zip_count(repo: &Path) -> usize {
    fs::read_dir(repo.join(".dev/reports/evidences"))
        .map(|files| files.count())
        .unwrap_or(0)
}

/// The cutoff of the saved terminal record and the latest time of any other record of the run.
fn lifecycle_cutoff(repo: &Path) -> (String, u64, u64) {
    let store = pipeline::report::EvidenceStore::open(&repo.join(".git")).unwrap();
    let terminal = store.read("guarded-run", "pipeline-terminal").unwrap();
    let latest = store
        .list_page("guarded-run", None, 256)
        .unwrap()
        .entries
        .into_iter()
        .map(|item| store.read("guarded-run", &item.record_id).unwrap())
        .filter(|record| {
            !matches!(
                record.source_kind.as_str(),
                "pipeline-terminal" | "archive-selection"
            )
        })
        .map(|record| record.recorded_at_unix_ms)
        .max()
        .unwrap_or_default();
    (
        terminal.content["outcome"].as_str().unwrap().to_owned(),
        terminal.content["cutoff_unix_ms"].as_u64().unwrap(),
        latest,
    )
}

#[test]
fn report_lifecycle_verified_goal_leaves_one_zip_and_replays_its_receipt() {
    let (repo, prompt) = lifecycle_goal_fixture(true);
    let root = repo.path().join(".dev/pipeline/goal");
    let (output, receipt) = lifecycle_handback(repo.path(), &prompt, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("evidence_zip: "), "{stdout}\n{stderr}");
    for removed in ["coordinator.json", "preflight.receipt.md"] {
        assert!(!root.join(removed).exists(), "{removed}\n{stderr}");
    }
    assert!(!receipt.exists(), "{stderr}");
    assert_eq!(lifecycle_zip_count(repo.path()), 1);
    let (outcome, cutoff, latest) = lifecycle_cutoff(repo.path());
    assert_eq!(outcome, "goal-verified");
    assert!(cutoff >= latest, "{cutoff} < {latest}");

    let (output, receipt) = lifecycle_handback(repo.path(), &prompt, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("evidence_zip: "), "{stdout}");
    assert!(fs::read_to_string(&receipt)
        .unwrap()
        .contains("decision: goal-verified"));
    assert_eq!(lifecycle_zip_count(repo.path()), 1);
}

#[test]
fn report_lifecycle_design_defect_leaves_one_zip_and_replays_for_display_only() {
    let (repo, prompt) = lifecycle_goal_fixture(false);
    let root = repo.path().join(".dev/pipeline/goal");
    let path = root.join("coordinator.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let accounting = saved["accounting_run"].clone();
    let mut state: CoordinatorState = serde_json::from_value(saved).unwrap();
    let event = state
        .bind_design_stop("design-defect:gate=contract;premise=retry;rounds=1-2")
        .unwrap();
    state.record_design_stop(event).unwrap();
    saved = serde_json::to_value(&state).unwrap();
    saved["accounting_run"] = accounting;
    fs::write(&path, saved.to_string()).unwrap();
    let (output, receipt) = lifecycle_handback(repo.path(), &prompt, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("evidence_zip: "), "{stdout}\n{stderr}");
    for removed in ["coordinator.json", "preflight.receipt.md"] {
        assert!(!root.join(removed).exists(), "{removed}\n{stderr}");
    }
    assert!(!receipt.exists(), "{stderr}");
    assert_eq!(lifecycle_zip_count(repo.path()), 1);
    let (outcome, cutoff, latest) = lifecycle_cutoff(repo.path());
    assert_eq!(outcome, "design-defect");
    assert!(cutoff >= latest, "{cutoff} < {latest}");

    let (output, receipt) = lifecycle_handback(repo.path(), &prompt, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("decision: design-defect"), "{stdout}");
    assert!(stdout.contains("evidence_zip: "), "{stdout}");
    assert!(!receipt.exists());
    assert_eq!(lifecycle_zip_count(repo.path()), 1);
}

#[test]
fn report_lifecycle_resumable_decisions_keep_records_and_write_no_zip() {
    for decision in [
        "retry-ceiling",
        "gal-defect",
        "format-repair",
        "stop-at",
        "human-required",
    ] {
        let task_id = fixture_task_id();
        // A reached stop target and a human handback need a checked task and a cleared cursor.
        let checked = matches!(decision, "stop-at" | "human-required");
        let (repo, prompt) = lifecycle_goal_fixture(checked);
        let root = repo.path().join(".dev/pipeline/goal");
        let mut text = fs::read_to_string(&prompt).unwrap();
        let blocked = match decision {
            "gal-defect" => Some("executor-failure:test"),
            "format-repair" => Some("format-repair:test"),
            "stop-at" => Some("executor-failure:test"),
            "human-required" => Some("security-or-protected-path-finding"),
            _ => None,
        };
        if checked {
            fs::remove_file(root.join("goal-verification.receipt.md")).unwrap();
        }
        match decision {
            "retry-ceiling" => {
                // The retry ceiling is read from the prompt of a run without a coordinator.
                fs::remove_file(root.join("coordinator.json")).unwrap();
                text = text.replace("Test Retry Count: 0", "Test Retry Count: 3");
                text.push_str(&format!(
                    "\n#### Retry Handoff — {task_id} / TEST\n\n- Status: OPEN\n"
                ));
            }
            "stop-at" => {
                let task_dir = root.join(&task_id);
                fs::create_dir_all(&task_dir).unwrap();
                for (ordinal, phase) in [(1, "implement"), (2, "test"), (3, "audit")] {
                    let dirty = if phase == "implement" {
                        "workdir_dirty_at_dispatch: []\n"
                    } else {
                        ""
                    };
                    fs::write(
                        task_dir.join(format!("{ordinal:06}-000001-000001-{task_id}-{phase}.log")),
                        format!("GAL-DISPATCH-LOG v1\nevidence_contract: v1\nexecutor: codex\ntask_id: {task_id}\nphase: {phase}\ntimestamp_start: 2026-10-15T00:00:0{ordinal}Z\n{dirty}terminal_state: completed\nattempt_id: attempt-{ordinal}\nsession_id: session-{ordinal}\nactual_model: model-{ordinal}\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"),
                    )
                    .unwrap();
                }
            }
            "human-required" => {
                let head = git_head(repo.path());
                text.push_str(&format!(
                    "\n#### Human Handback — security-protected-path\nStatus: OPEN\nReason: security-protected-path\nTask: {task_id}\nPhase: AUDIT\nProducer: AUDITOR\nProducer state: blocked\nNext human step: await the required decision\nWhat to check: the blocked task output\nExpected result: the output matches the task goal\nPass/fail rule: pass when every goal item is met\nGit HEAD: {head}\n"
                ));
            }
            _ => {}
        }
        fs::write(&prompt, &text).unwrap();
        fs::write(prompt.with_file_name("goal.md"), &text).unwrap();
        if let Some(reason) = blocked {
            let path = root.join("coordinator.json");
            let mut state: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            state["next_action"] = serde_json::to_value(NextAction::Blocked {
                reason: reason.into(),
            })
            .unwrap();
            fs::write(&path, state.to_string()).unwrap();
        }
        let extra: &[&str] = if decision == "stop-at" {
            &["--stop-at", &task_id]
        } else {
            &[]
        };
        let (output, receipt) = lifecycle_handback(repo.path(), &prompt, extra);
        let written = fs::read_to_string(&receipt).unwrap_or_default();
        assert!(
            written.contains(&format!("decision: {decision}")),
            "{decision}: {written}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(root.join("preflight.receipt.md").exists());
        assert_eq!(
            root.join("coordinator.json").exists(),
            decision != "retry-ceiling"
        );
        assert_eq!(lifecycle_zip_count(repo.path()), 0);
        assert!(
            pipeline::report::EvidenceStore::open(&repo.path().join(".git"))
                .unwrap()
                .read("guarded-run", "pipeline-terminal")
                .is_err()
        );
    }
}

/// The evidence line of one earlier AUDIT repair round with a regression that stays open.
fn lifecycle_repair_round(round: u8) -> String {
    format!(
        "Pipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":{round},\"attempt_id\":\"audit-{round}\",\"implement_fix_attempt_id\":\"fix-{round}\",\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"repair-gate\",\"premise_id\":\"repair-premise\",\"premise_text\":\"repair premise\",\"outcome\":\"fail\",\"findings\":[{{\"finding_id\":\"finding-{round}\",\"severity\":\"medium\",\"origin\":\"fix-regression\",\"resolution\":\"open\",\"evidence\":[\"still failing\"]}}]}}]}}\n",
        "a".repeat(64),
        "b".repeat(40),
        task = task(1),
    )
}

#[test]
fn report_lifecycle_driver_design_stop_defers_the_terminal_to_the_handback() {
    let history = format!(
        "\n{}{}",
        lifecycle_repair_round(1),
        lifecycle_repair_round(2)
    );
    let f = HostDriverFixture::open_phase_seeded("audit", None, Some(&history));
    let root = fs::canonicalize(f.repo.path()).unwrap();
    for round in [1, 2] {
        for (id, phase) in [
            (format!("audit-{round}"), "audit"),
            (format!("fix-{round}"), "fix"),
        ] {
            fs::write(
                root.join(format!("history-{id}.log")),
                format!(
                    "task_id: {}\nphase: {phase}\nterminal_state: completed\nattempt_id:       {id}\n",
                    task(1)
                ),
            )
            .unwrap();
        }
    }
    let scope = root.join(".dev/pipeline/host-driver");
    let location = hash(
        fs::canonicalize(&scope)
            .unwrap()
            .to_string_lossy()
            .as_bytes(),
    );
    let content = serde_json::json!({"run_id":"run-host"});
    let store = pipeline::report::EvidenceStore::open(&root.join(".git")).unwrap();
    store
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "run-association".into(),
            operation_id: "op-00000000000000c3".into(),
            run_id: format!("entry-scope-{}", &location[..24]),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "run-association".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();

    let output = host_verdict_resume_ok(&f);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        matches!(
            &f.state().next_action,
            NextAction::Blocked { reason } if reason.starts_with("design-defect:")
        ),
        "{:?}\n{}",
        f.state().next_action,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("terminal_record: deferred to pipeline-handback-check"),
        "{stdout}"
    );
    assert!(stdout.contains("run_id: run-host"), "{stdout}");
    assert!(store.read("run-host", "pipeline-terminal").is_err());

    // The handback reads the stop from an activated coordinator.
    let mut saved: serde_json::Value =
        serde_json::from_slice(&fs::read(&f.coordinator).unwrap()).unwrap();
    saved["activation_digest"] = serde_json::json!("activation-digest");
    fs::write(&f.coordinator, saved.to_string()).unwrap();
    assert!(Command::new("git")
        .current_dir(&root)
        .args(["branch", "-M", "main"])
        .status()
        .unwrap()
        .success());
    let receipt = scope.join("pipeline-handback-check.receipt.md");
    let output = common::gal_command!("pipeline-handback-check")
        .current_dir(&root)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .args([f.prompt.to_str().unwrap()])
        .args(["--receipt", receipt.to_str().unwrap()])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("evidence_zip: "), "{stdout}\n{stderr}");

    let terminal = store.read("run-host", "pipeline-terminal").unwrap();
    assert_eq!(terminal.content["outcome"], "design-defect");
    // The handback publishes its observation after it writes the receipt, under the same run.
    let observed = store
        .list_page("run-host", None, 256)
        .unwrap()
        .entries
        .into_iter()
        .map(|item| store.read("run-host", &item.record_id).unwrap())
        .find(|record| {
            record.source_kind == "transition"
                && record.content["request"]["command"] == "pipeline-handback-check"
        })
        .expect("the handback observation belongs to the run");
    assert!(observed.content["detail"]["receipt_text"]
        .as_str()
        .unwrap()
        .contains("decision: design-defect"));
    let cutoff = terminal.content["cutoff_unix_ms"].as_u64().unwrap();
    assert!(
        cutoff >= observed.recorded_at_unix_ms,
        "{cutoff} < {}",
        observed.recorded_at_unix_ms
    );
    assert!(!receipt.exists());
    assert_eq!(lifecycle_zip_count(&root), 1);
}

// The finalize boundary tests share one fixture: a goal run in a feature worktree whose handback
// check archives the run, and a main worktree that receives the plan.
struct FinalizeFixture {
    _main_dir: TempDir,
    outside: TempDir,
    main: PathBuf,
    feature: PathBuf,
    prompt: PathBuf,
    scope: PathBuf,
}

const FINALIZE_PROMPT: &str = ".dev/plans/goal.prompt.md";

impl FinalizeFixture {
    fn new() -> Self {
        let main_dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        lifecycle_base_commit(main_dir.path());
        let main = fs::canonicalize(main_dir.path()).unwrap();
        let feature = outside.path().join("feature");
        lifecycle_git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                feature.to_str().unwrap(),
            ],
        );
        let feature = fs::canonicalize(&feature).unwrap();
        let prompt = lifecycle_goal_scope(&feature, &main.join(".git"), true);
        let scope = feature.join(".dev/pipeline/goal");
        Self {
            _main_dir: main_dir,
            outside,
            main,
            feature,
            prompt,
            scope,
        }
    }

    fn gal(&self, root: &Path, args: &[&str]) -> std::process::Output {
        common::gal_command!(args[0])
            .current_dir(root)
            .env("HOME", self.outside.path())
            .env("USERPROFILE", self.outside.path())
            .args(&args[1..])
            .output()
            .unwrap()
    }

    fn value(output: &std::process::Output, key: &str) -> String {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{key}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}: ")))
            .unwrap_or_else(|| panic!("{key}: {stdout}"))
            .to_owned()
    }

    fn retired(&self, root: &Path) -> std::process::Output {
        self.gal(root, &["finalize-check", FINALIZE_PROMPT, "--retired-run"])
    }

    // The real handback check archives the run and removes its receipts.
    fn archive_by_handback(&self) {
        let (output, _) = lifecycle_handback(&self.feature, &self.prompt, &[]);
        assert!(
            Self::value(&output, "evidence_zip").ends_with("__goal__guarded-run.zip"),
            "{output:?}"
        );
        assert!(!self.scope.join("preflight.receipt.md").exists());
    }

    // Finalize merges the plan into main before it archives the worktree.
    fn merge_plan_and_record_usage(&self) {
        lifecycle_git(
            &self.feature,
            &["add", "-f", ".dev/plans", ".dev/mistake-register.md"],
        );
        lifecycle_git(&self.feature, &["commit", "-q", "-m", "plan"]);
        lifecycle_git(&self.main, &["merge", "-q", "feature"]);
        let root = &self.feature;
        let begun = self.gal(
            root,
            &[
                "usage",
                "begin",
                "--phase",
                "finalize",
                "--run",
                "guarded-run",
                "--worktree",
                root.to_str().unwrap(),
                "--host",
                "unknown",
            ],
        );
        let operation = Self::value(&begun, "operation_id");
        let ended = self.gal(
            root,
            &[
                "usage",
                "end",
                "--operation",
                &operation,
                "--status",
                "completed",
            ],
        );
        assert!(ended.status.success(), "{ended:?}");
    }

    fn boundary(&self, root: &Path, name: &str, prior: Option<&str>) -> String {
        let source = root.to_str().unwrap();
        let mut args = vec![
            "finalize-check",
            FINALIZE_PROMPT,
            "--archive",
            "--run",
            "guarded-run",
            "--source-worktree",
            source,
            "--boundary",
            name,
        ];
        if let Some(prior) = prior {
            args.extend(["--prior-proof", prior]);
        }
        let archived = self.gal(root, &args);
        let proof = Self::value(&archived, "archive_proof_id");
        let set = Self::value(&archived, "source_set_id");
        let verified = self.gal(
            root,
            &[
                "finalize-check",
                "--verify-archive",
                "--archive-proof",
                &proof,
                "--source-set",
                &set,
                "--run",
                "guarded-run",
                "--source-worktree",
                source,
                "--boundary",
                name,
            ],
        );
        Self::value(&verified, "terminal_operation_id");
        proof
    }
}

#[test]
fn report_lifecycle_finalize_archive_refuses_a_source_record_with_another_digest() {
    let fixture = FinalizeFixture::new();
    let (main, feature, scope) = (&fixture.main, &fixture.feature, &fixture.scope);
    assert_eq!(
        FinalizeFixture::value(&fixture.retired(feature), "retired_run"),
        "none"
    );
    fixture.archive_by_handback();
    assert_eq!(
        FinalizeFixture::value(&fixture.retired(feature), "run_id"),
        "guarded-run"
    );
    fixture.merge_plan_and_record_usage();

    // A record that names an archived file with another digest is still an uncovered source.
    let content = serde_json::json!({"receipt_path":scope.join("preflight.receipt.md"),
        "receipt_sha256":"0".repeat(64)});
    pipeline::report::EvidenceStore::open(&main.join(".git"))
        .unwrap()
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "foreign-digest".into(),
            operation_id: "op-00000000000000c4".into(),
            run_id: "guarded-run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "finalize".into(),
            source_kind: "source-registration".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    let refused = fixture.gal(
        feature,
        &[
            "finalize-check",
            FINALIZE_PROMPT,
            "--archive",
            "--run",
            "guarded-run",
            "--source-worktree",
            feature.to_str().unwrap(),
            "--boundary",
            "worktree-remove",
        ],
    );
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("uncovered registered source"),
        "{refused:?}"
    );
    // The store shards its files, so the two files of the added record are found by name.
    let mut pending = vec![main.join(".git/gal/evidence/v1/guarded-run")];
    let mut added = 0;
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("foreign-digest."))
        {
            fs::remove_file(path).unwrap();
            added += 1;
        }
    }
    assert_eq!(added, 2);
}

#[test]
fn report_lifecycle_finalize_boundaries_follow_the_real_terminal_archive() {
    let fixture = FinalizeFixture::new();
    let (main, feature) = (&fixture.main, &fixture.feature);
    fixture.archive_by_handback();
    fixture.merge_plan_and_record_usage();

    let removal = fixture.boundary(feature, "worktree-remove", None);
    lifecycle_git(
        main,
        &["worktree", "remove", "--force", feature.to_str().unwrap()],
    );
    let landing = fixture.boundary(main, "pipeline-clean", Some(&removal));
    lifecycle_git(
        main,
        &[
            "rm",
            "-q",
            ".dev/plans/goal.md",
            ".dev/plans/goal.prompt.md",
        ],
    );
    lifecycle_git(main, &["commit", "-q", "-m", "close the plan"]);
    let cleaned = fixture.gal(
        main,
        &[
            "pipeline-clean",
            FINALIZE_PROMPT,
            "--run",
            "guarded-run",
            "--archive-proof",
            &landing,
        ],
    );
    FinalizeFixture::value(&cleaned, "terminal_operation_id");

    // The later records of both boundaries are saved in the evidence store.
    let mut pending = vec![main.join(".git/gal/evidence/v1")];
    let mut saved = String::new();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.to_string_lossy().ends_with(".record.json")
            && path.to_string_lossy().contains("boundary-")
        {
            saved.push_str(&fs::read_to_string(path).unwrap());
        }
    }
    for kind in ["boundary-archive", "boundary-verified", "boundary-cleanup"] {
        assert!(saved.contains(kind), "{kind}");
    }
    assert_eq!(lifecycle_zip_count(main), 1);
}

#[test]
fn report_lifecycle_archive_failure_keeps_the_handback_decision_and_exit_code() {
    for decision in ["goal-verified", "design-defect"] {
        let (repo, prompt) = lifecycle_goal_fixture(decision == "goal-verified");
        let root = repo.path().join(".dev/pipeline/goal");
        if decision == "design-defect" {
            let path = root.join("coordinator.json");
            let mut saved: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let accounting = saved["accounting_run"].clone();
            let mut state: CoordinatorState = serde_json::from_value(saved).unwrap();
            let event = state
                .bind_design_stop("design-defect:gate=contract;premise=retry;rounds=1-2")
                .unwrap();
            state.record_design_stop(event).unwrap();
            saved = serde_json::to_value(&state).unwrap();
            saved["accounting_run"] = accounting;
            fs::write(&path, saved.to_string()).unwrap();
        }
        // The ZIP cannot be written below a file.
        fs::write(repo.path().join(".dev/reports"), "not a directory").unwrap();
        let (output, receipt) = lifecycle_handback(repo.path(), &prompt, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{decision}: {stdout}\n{stderr}"
        );
        let written = fs::read_to_string(&receipt).unwrap_or_default();
        assert!(
            written.contains(&format!("decision: {decision}")),
            "{decision}: {written}"
        );
        assert!(stderr.contains("pipeline archive failed"), "{stderr}");
        assert!(
            stderr.contains("retry: gal finalize-check")
                && stderr.contains("--boundary pipeline-terminal --run guarded-run"),
            "{stderr}"
        );
        assert!(!stdout.contains("evidence_zip: "), "{stdout}");
        assert!(root.join("preflight.receipt.md").exists());
        assert_eq!(lifecycle_zip_count(repo.path()), 0);
    }
}
