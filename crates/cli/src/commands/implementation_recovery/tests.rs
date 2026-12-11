use super::*;

#[test]
fn canonical_execution_recovery_allowlist_refuses_missing_or_empty_files() {
    let task = format!("T-{:02}", 1);
    let prompt =
        |files: &str| format!("## Tasks\n\n- [ ] {task} — Touches `src/narrative.rs`.\n{files}");
    let (_, paths) = task_contract(&prompt("  - **Files**: `src/declared.rs`\n"), &task).unwrap();
    assert_eq!(paths, HashSet::from(["src/declared.rs".to_string()]));
    for files in ["", "  - **Files**:\n"] {
        let error = task_contract(&prompt(files), &task)
            .map(|_| ())
            .unwrap_err();
        assert!(
            error.contains("no affected-file allowlist")
                && error.contains(&format!("invalid Files field for {task}")),
            "{files:?}: {error}"
        );
    }
}

/// Runs in a child of this test binary whose working directory is a fixture
/// repository, because the dispatch reads the branch and the abbreviated
/// head from its working directory.
#[test]
fn canonical_execution_recovery_digest_matches_the_dispatched_spec() {
    const CHILD: &str = "GAL_RECOVERY_PARITY_CHILD";
    let task = format!("T-{:02}", 1);
    let git = |root: &Path, args: &[&str]| git_text(root, args).unwrap().trim().to_owned();
    let relative = ".dev/plans/parity.prompt.md";
    if std::env::var_os(CHILD).is_none() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "core.abbrev", "7"]);
        git(repo, &["config", "user.name", "Fixture"]);
        git(repo, &["config", "user.email", "fixture@example.invalid"]);
        git(repo, &["config", "commit.gpgsign", "false"]);
        fs::create_dir_all(repo.join(".dev/plans")).unwrap();
        fs::write(repo.join(".gitignore"), ".dev/pipeline/\n").unwrap();
        fs::write(
                repo.join(relative),
                format!(
                    "## Tasks\n\n- [ ] {task} — Parity.\n  - **Files**: `product.txt`\n  - **Change**: Mentions `src/narrative.rs`.\n"
                ),
            )
            .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "fixture"]);
        let output = Command::new(std::env::current_exe().unwrap())
                .current_dir(repo)
                .env(CHILD, "1")
                .args([
                    "commands::implementation_recovery::tests::canonical_execution_recovery_digest_matches_the_dispatched_spec",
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

    let repo = std::env::current_dir().unwrap();
    let prompt = repo.join(relative);
    let task_dir = Path::new(".dev/pipeline/parity").join(&task);
    fs::create_dir_all(repo.join(&task_dir)).unwrap();
    let receipt = repo
        .join(&task_dir)
        .join(format!("{task}-implement.receipt.md"));
    fs::write(&receipt, "implement receipt\n").unwrap();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let dispatched = crate::commands::run_state::prompt_spec::build_spec_from_prompt(
        &prompt,
        &repo,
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
    let location = Location {
        repo: repo.clone(),
        prompt: PathBuf::from(relative),
        scope: "parity".into(),
        task: task.clone(),
        task_dir,
        recovery_dir: repo.join(".dev/pipeline/parity/recovery"),
        store: EvidenceStore::open(&repo.join(".git")).unwrap(),
        record_key: "parity".into(),
    };
    let verify = |spec: &str| {
        let header = format!(
                "commit: {base}\nplan_scope: {relative}\nprompt_sha256: {}\nreceipt_sha256: {}\ndiff_sha256: {}\nspec_sha256: {}\ngit_branch: main\ntimestamp_start: {generated}\n",
                digest_bytes(&fs::read(&prompt).unwrap()),
                digest_bytes(&fs::read(&receipt).unwrap()),
                digest_bytes(&[]),
                digest_bytes(spec.as_bytes()),
            );
        verify_v2(&location, &header, &base, &[])
    };

    assert!(!dispatched.contains("- `src/narrative.rs`"), "{dispatched}");
    assert_eq!(verify(&dispatched), Ok(()), "{dispatched}");

    // The generic assembly widens through the task block. The rebuild must
    // not reproduce its digest.
    let widened = pipeline::task_spec::assemble_task_spec(&pipeline::task_spec::TaskSpecInput {
        task_scope: &task,
        phase: "implement",
        prompt_path: relative,
        prompt_body: &fs::read_to_string(&prompt).unwrap(),
        generated,
        git_branch: "main",
        git_head: &base[..7],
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
    assert_eq!(
        verify(&widened),
        Err("v2 implementation specification cannot be verified".into())
    );
}

#[test]
fn recovery_witness() {
    run_recovery_fixture("recovery_witness", false, false);
}

#[test]
fn ordinary_supersession() {
    run_recovery_fixture("ordinary_supersession", true, false);
}

#[test]
fn unified_audit_phases_recovery_requires_only_test_when_audit_is_not_required() {
    run_recovery_fixture(
        "unified_audit_phases_recovery_requires_only_test_when_audit_is_not_required",
        false,
        true,
    );
}

fn run_recovery_fixture(case: &str, supersession: bool, exempt: bool) {
    const CHILD: &str = "GAL_RECOVERY_WITNESS_CHILD";
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    let executable_sha = digest_bytes(&fs::read(&executable).unwrap());
    if std::env::var_os(CHILD).is_some() {
        let repo = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(
            executable.parent().unwrap(),
            repo.join("target/gal-pipeline/bin").join(&executable_sha)
        );
        assert!(repo.join(".git").is_dir());
        check_recovery_witness(repo, &executable, executable_sha, supersession, exempt);
        return;
    }

    let temp = tempfile::TempDir::new().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    git_text(&repo, &["init", "-q"]).unwrap();
    let generation = repo.join("target/gal-pipeline/bin").join(executable_sha);
    fs::create_dir_all(&generation).unwrap();
    let private_executable = generation.join(format!("gal{}", std::env::consts::EXE_SUFFIX));
    fs::copy(executable, &private_executable).unwrap();
    let output = Command::new(private_executable)
        .current_dir(&repo)
        .env(CHILD, "1")
        .args([
            &format!("commands::implementation_recovery::tests::{case}"),
            "--exact",
            "--nocapture",
        ])
        .output()
        .unwrap();
    temp.close().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check_recovery_witness(
    repo: PathBuf,
    executable: &Path,
    executable_sha: String,
    supersession: bool,
    exempt: bool,
) {
    let git = |args: &[&str]| git_text(&repo, args).unwrap().trim().to_owned();
    let product = if exempt {
        "src/product.txt"
    } else {
        "product.txt"
    };
    let risk = if exempt { "  - **Risk**: none\n" } else { "" };
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    let task = format!("T-{:02}", 1);
    let prompt_path = Path::new(".dev/plans/adoption.prompt.md");
    let task_block = format!("## Tasks\n\n- [ ] {task} — Fixture\n{risk}  - **Files**:\n    - `{product}`\n  - **Acceptance**: Verify fixture.\n");
    fs::create_dir_all(repo.join(".dev/plans")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join(".gitignore"), ".dev/pipeline/\n/target/\n").unwrap();
    fs::write(repo.join(prompt_path), &task_block).unwrap();
    fs::write(
        repo.join(".dev/project.md"),
        "## Protected Paths\n\n- `plugins/`\n",
    )
    .unwrap();
    fs::write(repo.join(product), "base\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    // The common base resolves: HEAD is the tip of main, so refs/gal/last-good decides.
    git(&["branch", "-M", "main"]);
    git(&["update-ref", "refs/gal/last-good", &base]);
    fs::write(repo.join(product), "retained\n").unwrap();
    git(&["add", product]);
    git(&["commit", "-qm", "retained"]);
    let final_commit = git(&["rev-parse", "HEAD"]);
    let prompt = format!("# Plan\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: {base}\nTask Final Commit: {final_commit}\n\n{task_block}");
    fs::write(repo.join(prompt_path), &prompt).unwrap();
    let location = Location::new(&repo, prompt_path, &task).unwrap();
    let run = "recovery-fixture";
    let common = repo.join(".git");
    let executable_path = binding_path_text(executable);
    let prompt_sha = digest_bytes(task_block.as_bytes());
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: "standalone".into(),
        worktree_root: binding_path_text(&repo),
        executable_path: executable_path.clone(),
        executable_sha256: executable_sha.clone(),
    }
    .digest()
    .unwrap();
    let mut execution_input = Vec::new();
    for part in ["standalone", &executable_path, &executable_sha, &prompt_sha] {
        execution_input.extend_from_slice(&(part.len() as u64).to_be_bytes());
        execution_input.extend_from_slice(part.as_bytes());
    }
    let preflight = format!("prompt: adoption.prompt.md\nrun_id: {run}\nhost: none\ndispatch_mode: routed\nbinding_scope: standalone\nexecution_digest: {}\nexecution_binding_sha256: {binding}\nexecutable_path: {executable_path}\nexecutable_sha256: {executable_sha}\noverall: pass\n", digest_bytes(&execution_input));
    let pin = location.pin_path();
    put(&repo, &pin, preflight.as_bytes()).unwrap();
    super::super::report_capture::associate_run(&common, &repo.join(&pin), run, "fixture-op")
        .unwrap();
    let publish = |id: &str, kind: &str, attempt: Option<&str>, content: Value| {
        location
            .store
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: id.into(),
                operation_id: attempt.unwrap_or("fixture-op").into(),
                run_id: run.into(),
                plan_generation: Some("adoption".into()),
                task_id: Some(task.clone()),
                attempt_id: attempt.map(str::to_owned),
                parent_attempt_id: None,
                phase: "implement".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    };
    publish(
        "run",
        "run",
        None,
        json!({
            "workload": "pipeline", "worktree": binding_path_text(&repo), "prompt_path": prompt_path,
            "prompt_sha256": prompt_sha, "git_base": base, "executable_path": executable_path, "executable_sha256": executable_sha,
        }),
    );
    publish(
        "fixture-transition",
        "transition",
        None,
        json!({
            "request": {"command":"pipeline-preflight", "prompt":prompt_path, "receipt":pin},
            "detail": {"outcome":"pass", "receipt_text":preflight, "receipt_sha256":digest_bytes(preflight.as_bytes())},
        }),
    );
    let former = format!("0000000001-000000000-000000-{task}-implement-codex.log");
    let latest = format!("0000000003-000000000-000000-{task}-implement-codex.log");
    let dirty = format!("[\"{product}\"]");
    for (file, attempt, start, terminal, exit, dirt) in [
        (&former, "first", 1, "timeout-midrun", "none", "[]"),
        (&latest, "retry", 3, "no-writeback", "0", dirty.as_str()),
    ] {
        let stream = json!({"type":"thread.started", "thread_id":attempt});
        let log = format!("GAL-DISPATCH-LOG v1\nattempt_id: {attempt}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{}s\nexecutor: codex\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: {exit}\nterminal_state: {terminal}\nsession_id: {attempt}\nroute_digest: sha256:{}\nworkdir_dirty_at_dispatch: {dirt}\n---STDOUT---\n{stream}\n---STDERR---\n", start + 1, &base[..8], "a".repeat(64));
        put(&repo, &location.task_dir.join(file), log.as_bytes()).unwrap();
        publish(
            &format!("expected-{attempt}"),
            "attempt-expected",
            Some(attempt),
            json!({"status": "expected"}),
        );
        publish(
            &format!("usage-{attempt}-fixture"),
            "attempt-usage",
            Some(attempt),
            json!({}),
        );
    }
    let implementation_receipt = location
        .task_dir
        .join(format!("{task}-implement.receipt.md"));
    put(&repo, &implementation_receipt, b"Implementation delivery\n").unwrap();
    let auth = location.task_dir.join("approval.md");
    put(&repo, &auth, format!("version: 1\nscope: adoption\ntask: {task}\nrun_id: {run}\nbase_commit: {base}\nfinal_commit: {final_commit}\nstatement: Adopt the retained fixture.\ndate: 2026-11-19\nsource: Fixture owner\n").as_bytes()).unwrap();
    let sources = collect_sources(&location, &prompt, &auth, RecoverySnapshot::Current).unwrap();
    let candidate = json!({"version": 1, "mode": MODE, "sources": sources.value(),
            "artifacts": artifact_snapshot(&location, &sources.delta).unwrap(), "prior_logs": {}});
    if supersession {
        assert!(matches!(
            select_verification(&repo, prompt_path, &prompt, &task).unwrap(),
            VerificationSelection::Ordinary
        ));
    }
    location.publish(CANDIDATE, &sources, &candidate).unwrap();
    if supersession {
        let (mirror, receipt) = publication_paths(&location, CANDIDATE);
        put(
            &repo,
            &mirror,
            &serde_json::to_vec_pretty(&candidate).unwrap(),
        )
        .unwrap();
        put(
            &repo,
            &receipt,
            recovery_receipt(CANDIDATE, &candidate).unwrap().as_bytes(),
        )
        .unwrap();
        check_completed_correction(&location, git, &prompt, &sources, &implementation_receipt);
    }
    let adoption = adoption_binding(&candidate, &sources).unwrap();
    let publish_phase = |attempt: &str, phase: &str, kind: &str, content: Value| {
        let record = EvidenceRecord {
            schema_version: 1,
            event_id: format!("{kind}-{attempt}"),
            operation_id: attempt.into(),
            run_id: run.into(),
            plan_generation: Some(prompt_sha.clone()),
            task_id: Some(task.clone()),
            attempt_id: Some(attempt.into()),
            parent_attempt_id: (kind == PLACEMENT).then(|| "retry".into()),
            phase: phase.into(),
            source_kind: kind.into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: value_digest(&content).unwrap(),
            content,
        };
        location.store.publish(&record).unwrap();
        record.content_hash
    };
    assert_eq!(
        verification(&location, &sources, &candidate).unwrap(),
        (None, None)
    );
    let phases: &[(&str, u32)] = if exempt {
        &[("test", 5)]
    } else {
        &[("test", 5), ("audit", 7)]
    };
    for &(phase, start) in phases {
        if phase == "audit" && !supersession {
            let (mirror, receipt) = publication_paths(&location, CANDIDATE);
            put(
                &repo,
                &mirror,
                &serde_json::to_vec_pretty(&candidate).unwrap(),
            )
            .unwrap();
            put(
                &repo,
                &receipt,
                recovery_receipt(CANDIDATE, &candidate).unwrap().as_bytes(),
            )
            .unwrap();
            let refused = recover(&repo, prompt_path, &task, &auth, false).unwrap_err();
            assert!(refused.contains("AUDIT adoption APPROVE"), "{refused}");
        }
        let raw = if phase == "test" {
            "Verdict: PASS\nEvidence: Fixture passed.\n".to_owned()
        } else {
            format!("<!-- AUDIT_REVIEW: CLEAR -->\nRecovery Adoption: APPROVE {adoption}\n")
        };
        let input = publish_phase(
            phase,
            phase,
            "phase-binding",
            json!({
                "run_id": run, "task": task, "phase": phase, "attempt": phase, "prompt_sha256": prompt_sha,
                "head_sha": final_commit, "snapshots": {}, "membership": null,
                "expected_workdir_observation_version": 1,
            }),
        );
        let raw_evidence = publish_phase(
            phase,
            phase,
            "phase",
            json!({
                "raw_bytes": raw.as_bytes(), "raw_content": raw, "validation_error": null,
            }),
        );
        let observation = publish_phase(
            phase,
            phase,
            "workdir-observation",
            json!({
                "native_terminal_state": "completed", "status": "unchanged", "changed_paths": null,
                "sampled_before": "before", "sampled_after": "after",
                "before_paths_sha256": "1".repeat(64), "after_paths_sha256": "1".repeat(64),
            }),
        );
        let stdout =
            format!("\n{{\"type\":\"thread.started\",\"thread_id\":\"{phase}-session\"}}\n");
        let stderr = "\n";
        let log = format!("GAL-DISPATCH-LOG v1\nattempt_id: {phase}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{}s\nexecutor: codex\nphase: {phase}\ntask_id: {task}\ngit_head: {}\nexit_code: 0\nterminal_state: completed\nsession_id: {phase}-session\n---STDOUT---{stdout}---STDERR---{stderr}", start + 1, &final_commit[..8]);
        let log_path = location.task_dir.join(format!(
            "{start:010}-000000000-000000-{task}-{phase}-codex.log"
        ));
        put(&repo, &log_path, log.as_bytes()).unwrap();
        assert!(
            verification(&location, &sources, &candidate).is_err(),
            "raw evidence without placement"
        );
        publish_phase(
            phase,
            phase,
            PLACEMENT,
            json!({
                "version": 1, "binding": adoption, "session": format!("{phase}-session"), "executor": "codex",
                "log_path": path_text(&log_path).unwrap(), "log_sha256": digest_bytes(log.as_bytes()),
                "stdout_sha256": digest_bytes(stdout.as_bytes()), "stderr_sha256": digest_bytes(stderr.as_bytes()),
                "receipt_sha256": digest_bytes(raw.as_bytes()), "phase_evidence_sha256": raw_evidence,
                "phase_binding_sha256": input, "observation_sha256": observation, "artifacts": candidate["artifacts"],
                "prompt_sha256": prompt_sha, "spec_sha256": "2".repeat(64), "placed_prompt_sha256": "3".repeat(64),
            "dispatch_diff_sha256": "4".repeat(64), "native_spec_sha256": "2".repeat(64),
            }),
        );
    }
    let (test, audit) = verification(&location, &sources, &candidate).unwrap();
    if exempt {
        assert!(test.is_some() && audit.is_none());
        let (mirror, receipt) = publication_paths(&location, CANDIDATE);
        put(
            &repo,
            &mirror,
            &serde_json::to_vec_pretty(&candidate).unwrap(),
        )
        .unwrap();
        put(
            &repo,
            &receipt,
            recovery_receipt(CANDIDATE, &candidate).unwrap().as_bytes(),
        )
        .unwrap();
        recover(&repo, prompt_path, &task, &auth, false).unwrap();
        let sealed = location.record(EVENT).unwrap().unwrap();
        assert!(sealed["audit"].is_null());
        assert_eq!(
            validate_record(&location, &prompt, &sealed).unwrap(),
            sources
        );
        assert!(read_recovery(&repo, prompt_path, &prompt, &task)
            .unwrap()
            .is_some());
        assert_eq!(recovery_phases(&location).unwrap(), ["test"]);
        return;
    }
    assert_eq!(recovery_phases(&location).unwrap(), ["test", "audit"]);
    let record = json!({"version":1, "mode":MODE, "limitation":LIMITATION, "sources":sources.value(),
            "candidate_sha256": value_digest(&candidate).unwrap(), "test": test, "audit": audit});
    location.publish(EVENT, &sources, &record).unwrap();
    let durable = location.record(EVENT).unwrap().unwrap();
    assert_eq!(
        validate_record(&location, &prompt, &durable).unwrap(),
        sources
    );
    for (kind, value) in [(CANDIDATE, &candidate), (EVENT, &durable)] {
        let (mirror, receipt) = publication_paths(&location, kind);
        put(&repo, &mirror, &serde_json::to_vec_pretty(value).unwrap()).unwrap();
        put(
            &repo,
            &receipt,
            recovery_receipt(kind, value).unwrap().as_bytes(),
        )
        .unwrap();
    }
    let recovered = read_recovery(&repo, prompt_path, &prompt, &task)
        .unwrap()
        .unwrap();
    assert_eq!(recovered.retry_started, 3);
    assert_eq!(recovered.test_started, 5);
    assert!(recovered.test_tier.is_none());
    if supersession {
        assert!(matches!(
            select_verification(&repo, prompt_path, &prompt, &task).unwrap(),
            VerificationSelection::Sealed
        ));
        return;
    }
    for status in ["unavailable", "unsampled", "observed-change"] {
        assert!(check_observation(&json!({
            "native_terminal_state": "completed", "status": status,
            "sampled_before": "before", "sampled_after": "after", "changed_paths": null,
            "before_paths_sha256": "1".repeat(64), "after_paths_sha256": "1".repeat(64),
        }))
        .is_err());
    }
    for key in [
        "binding",
        "spec_sha256",
        "stdout_sha256",
        "observation_sha256",
        "receipt_sha256",
        "session",
        "artifacts",
    ] {
        let mut rejected = durable.clone();
        rejected["audit"]["placement"][key] = Value::Null;
        assert!(
            validate_record(&location, &prompt, &rejected).is_err(),
            "{key}"
        );
    }
    for finding in [
        "".into(),
        format!("Recovery Adoption: REVISE {adoption}"),
        "Recovery Adoption: APPROVE different".into(),
    ] {
        assert!(check_phase_verdict(
            "audit",
            &format!("<!-- AUDIT_REVIEW: CLEAR -->\n{finding}"),
            &adoption
        )
        .is_err());
    }
    for prefix in ["workdir-observation", "phase-binding", PLACEMENT, "phase"] {
        let file = common.join(format!(
            "gal/evidence/v1/{run}/evidence/{prefix}-audit.manifest.json"
        ));
        let bytes = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert!(
            validate_record(&location, &prompt, &durable).is_err(),
            "{prefix}"
        );
        fs::write(file, bytes).unwrap();
    }
    assert!(validate_record(&location, &prompt.replace(&final_commit, &base), &durable).is_err());
    fs::write(repo.join("product.txt"), "altered\n").unwrap();
    assert!(validate_record(&location, &prompt, &durable).is_err());
    fs::write(repo.join("product.txt"), "retained\n").unwrap();
    let log_path = repo.join(&location.task_dir).join(&latest);
    let retry = fs::read_to_string(&log_path).unwrap();
    fs::write(
        &log_path,
        retry.replace("terminal_state:", "evidence_contract: v2\nterminal_state:"),
    )
    .unwrap();
    assert!(validate_record(&location, &prompt, &durable).is_err());
    fs::write(&log_path, &retry).unwrap();
    let scan = scan_plan_log_dir(&repo.join(&location.task_dir), &task);
    assert!(matches!(
        pipeline::converge_phase::classify_phase(&scan.attempts_by_phase["implement"], true, false),
        pipeline::converge_phase::PhaseVerdict::FailClosed(_)
    ));
    let newer = repo.join(&location.task_dir).join(format!(
        "0000000005-000000000-000000-{task}-implement-codex.log"
    ));
    fs::write(&newer, retry.replace("no-writeback", "completed")).unwrap();
    assert!(validate_record(&location, &prompt, &durable).is_err());
    fs::remove_file(newer).unwrap();

    // A host implement `no-writeback` attempt after the sealed record, as a reopened run
    // produces for a committed task. Its HEAD headers hold the head part of the committed-task
    // witness rule, but this prompt does not tick the task, so the witness does not hold. The
    // implementation history scan treats the attempt as a newer implement attempt and the
    // sealed recovery stops validating, so converge-check, handback-check and the TEST/AUDIT
    // open all fail closed through `read_recovery`. The verification log scans read only
    // TEST and AUDIT attempts, so the implement attempt leaves them unchanged.
    let logs_before = verification_logs(&location).unwrap();
    let head = git_text(&repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let host_log = location
        .task_dir
        .join("host-attempts")
        .join(format!("host_9-{task}-implement.log.md"));
    put(
            &repo,
            &host_log,
            format!(
                "GAL-DISPATCH-LOG v1\ntimestamp_start: epoch+9s\nattempt_id: host_9\nexecutor: host-subagent\nhost: claude\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: none\nterminal_state: no-writeback\nsession_id: host-session\n{}: {head}\n{}: {head}\n---STDOUT---\n\n---STDERR---\n\n",
                &head[..8],
                dispatch::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER,
                dispatch::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER,
            )
            .as_bytes(),
        )
        .unwrap();
    let history = implementation_history(&location).unwrap();
    let latest_host = history.last().unwrap();
    assert_eq!(
        latest_host
            .headers
            .get("terminal_state")
            .map(String::as_str),
        Some("no-writeback")
    );
    assert!(super::super::converge_check::host_no_writeback_head_unmoved(latest_host));
    assert!(validate_record(&location, &prompt, &durable).is_err());
    assert!(read_recovery(&repo, prompt_path, &prompt, &task).is_err());
    assert_eq!(verification_logs(&location).unwrap(), logs_before);

    // D-45: once the task is committed, the same attempt on the recovered commit is passed
    // over, and any number of such attempts may follow. Every other later attempt stays
    // fail-closed.
    let ticked = prompt.replace(
        &format!("- [ ] {task} — Fixture"),
        &format!("- [x] {task} — Fixture *({final_commit})*"),
    );
    assert_ne!(ticked, prompt);
    let host_attempt = |id: &str, start: u32, state: &str, open: &str, close: &str| {
        format!(
            "GAL-DISPATCH-LOG v1\ntimestamp_start: epoch+{start}s\nattempt_id: {id}\nexecutor: host-subagent\nhost: claude\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: none\nterminal_state: {state}\nsession_id: host-session\n{}: {open}\n{}: {close}\n---STDOUT---\n\n---STDERR---\n\n",
            &head[..8],
            dispatch::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER,
            dispatch::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER,
        )
    };
    let write_host = |text: &str| fs::write(repo.join(&host_log), text).unwrap();
    fs::write(repo.join(prompt_path), &ticked).unwrap();
    write_host(&host_attempt(
        "host_9",
        9,
        "no-writeback",
        &final_commit,
        &final_commit,
    ));
    assert!(
        read_recovery(&repo, prompt_path, &ticked, &task)
            .unwrap()
            .is_some(),
        "a no-change host attempt on the recovered commit is passed over"
    );
    let second = location
        .task_dir
        .join("host-attempts")
        .join(format!("host_10-{task}-implement.log.md"));
    put(
        &repo,
        &second,
        host_attempt("host_10", 10, "no-writeback", &final_commit, &final_commit).as_bytes(),
    )
    .unwrap();
    assert!(
        read_recovery(&repo, prompt_path, &ticked, &task)
            .unwrap()
            .is_some(),
        "any number of such attempts may follow"
    );
    // The close that published the latest log decides on the same recovery.
    assert!(super::super::converge_check::host_close_committed_witness(
        &repo,
        &repo.join(prompt_path),
        &task
    ));
    let moved = "f".repeat(40);
    for (label, text) in [
        (
            "moved head",
            host_attempt("host_10", 10, "no-writeback", &final_commit, &moved),
        ),
        (
            "head is not the sealed final commit",
            host_attempt("host_10", 10, "no-writeback", &base, &base),
        ),
        (
            "another terminal state",
            host_attempt("host_10", 10, "completed", &final_commit, &final_commit),
        ),
        (
            "unreadable log",
            "GAL-DISPATCH-LOG v1\nattempt_id: host_10\n".to_owned(),
        ),
    ] {
        fs::write(repo.join(&second), text).unwrap();
        assert!(
            read_recovery(&repo, prompt_path, &ticked, &task).is_err(),
            "{label}"
        );
        assert!(
            !super::super::converge_check::host_close_committed_witness(
                &repo,
                &repo.join(prompt_path),
                &task
            ),
            "{label}"
        );
    }
    fs::remove_file(repo.join(&second)).unwrap();
    // A task that is not committed holds no witness, so the attempt is not passed over.
    fs::write(repo.join(prompt_path), &prompt).unwrap();
    assert!(read_recovery(&repo, prompt_path, &prompt, &task).is_err());
    fs::remove_file(repo.join(&host_log)).unwrap();
    assert!(read_recovery(&repo, prompt_path, &prompt, &task)
        .unwrap()
        .is_some());
    let usage_manifest = common.join(format!(
        "gal/evidence/v1/{run}/evidence/usage-retry-fixture.manifest.json"
    ));
    fs::remove_file(usage_manifest).unwrap();
    assert!(validate_record(&location, &prompt, &durable).is_err());
}

fn check_completed_correction(
    location: &Location,
    git: impl Fn(&[&str]) -> String,
    original_prompt: &str,
    sources: &Sources,
    implementation_receipt: &Path,
) {
    let repo = &location.repo;
    let task = &location.task;
    let prompt_path = &location.prompt;
    let select = |prompt| select_verification(repo, prompt_path, prompt, task);
    assert!(matches!(
        select(original_prompt).unwrap(),
        VerificationSelection::Candidate(..)
    ));
    let lease =
        acquire_prompt_writer_lease(repo, &repo.join(prompt_path), None, "verify-fixture").unwrap();
    let (mirror, receipt) = publication_paths(location, CANDIDATE);
    let retained = [read(repo, &mirror).unwrap(), read(repo, &receipt).unwrap()];
    let publication = read_published_record(location, CANDIDATE).unwrap().unwrap();
    fs::write(repo.join("product.txt"), "corrected\n").unwrap();
    git(&["add", "product.txt"]);
    git(&["commit", "-qm", "correction"]);
    let corrected = git(&["rev-parse", "HEAD"]);
    let prompt = original_prompt.replace(&sources.final_commit, &corrected);
    fs::write(repo.join(prompt_path), &prompt).unwrap();

    let epoch_ms = publication.recorded_at_unix_ms + 1;
    let start = epoch_ms / 1000;
    let attempt = "correction";
    let run = &sources.current_run_id;
    let expected = json!({"status": "expected"});
    for (id, kind, task, content) in [
        ("expected-correction", "attempt-expected", None, expected),
        (
            "usage-correction-fixture",
            "attempt-usage",
            Some(task.clone()),
            json!({}),
        ),
    ] {
        location
            .store
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: id.into(),
                operation_id: attempt.into(),
                run_id: run.clone(),
                plan_generation: Some(location.scope.clone()),
                task_id: task,
                attempt_id: Some(attempt.into()),
                parent_attempt_id: None,
                phase: "implement".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: epoch_ms,
                content_hash: value_digest(&content).unwrap(),
                content,
            })
            .unwrap();
    }
    let native_log = location.task_dir.join(format!(
        "{start:010}-000000000-000000-{task}-implement-codex.log"
    ));
    let stream = json!({"type":"thread.started","thread_id":"correction-session"});
    let complete = format!("GAL-DISPATCH-LOG v1\nattempt_id: {attempt}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{start}s\nexecutor: codex\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: 0\nterminal_state: completed\nsession_id: correction-session\nroute_digest: {}\nworkdir_dirty_at_dispatch: []\n---STDOUT---\n{stream}\n---STDERR---\n", &sources.final_commit[..8], sources.retry_attempt.route_digest);
    put(repo, &native_log, complete.as_bytes()).unwrap();
    assert!(matches!(
        select(&prompt).unwrap(),
        VerificationSelection::Ordinary
    ));
    for altered in [
        complete.replace("terminal_state: completed", "terminal_state: no-writeback"),
        complete.replace(
            "terminal_state: completed",
            "terminal_state: timeout-midrun",
        ),
        complete.replace("terminal_state: completed", "terminal_state: started"),
        complete.replace("task_id: ", "task_id: different-"),
        complete.replace("attempt_id: correction", "attempt_id: unbound-correction"),
        complete.replace(
            "session_id: correction-session",
            "session_id: other-session",
        ),
        complete.replace("[]", "[\"product.txt\"]"),
        complete.replace(
            &sources.retry_attempt.route_digest,
            &format!("sha256:{}", "b".repeat(64)),
        ),
        complete.replace("terminal_state:", "evidence_contract: v2\nterminal_state:"),
        complete.replace(&format!("epoch+{start}s"), "epoch+5s"),
    ] {
        fs::write(repo.join(&native_log), &altered).unwrap();
        assert!(select(&prompt).is_err(), "{altered}");
    }
    fs::write(repo.join(&native_log), &complete).unwrap();
    let candidate_receipt = repo.join(&receipt);
    fs::write(&candidate_receipt, "Changed candidate receipt.\n").unwrap();
    assert!(select(&prompt).err().unwrap().contains("publication"));
    fs::write(candidate_receipt, &retained[1]).unwrap();
    let newest = location.task_dir.join(format!(
        "{:010}-000000000-000000-{task}-implement-codex.log",
        start + 1
    ));
    put(
        repo,
        &newest,
        complete
            .replace("attempt_id: correction", "attempt_id: receipt-only")
            .replace(&format!("epoch+{start}s"), &format!("epoch+{}s", start + 1))
            .replace("terminal_state: completed", "terminal_state: no-writeback")
            .as_bytes(),
    )
    .unwrap();
    assert!(select(&prompt)
        .err()
        .unwrap()
        .contains("invalid routed completed attempt"));
    fs::remove_file(repo.join(newest)).unwrap();
    let pin = location.pin_path();
    let pin_bytes = read_text(repo, &pin).unwrap();
    fs::write(repo.join(&pin), pin_bytes.replace(run, "wrong-run")).unwrap();
    assert!(select(&prompt).is_err());
    fs::write(repo.join(pin), pin_bytes).unwrap();
    let implementation_bytes = read(repo, implementation_receipt).unwrap();
    fs::write(
        repo.join(implementation_receipt),
        "Changed historical receipt.\n",
    )
    .unwrap();
    assert!(select(&prompt).is_err());
    fs::write(repo.join(implementation_receipt), implementation_bytes).unwrap();
    fs::write(repo.join("outside.txt"), "Outside scope.\n").unwrap();
    assert!(select(&prompt).err().unwrap().contains("clean product"));
    git(&["add", "outside.txt"]);
    git(&["commit", "-qm", "out of scope"]);
    let out_of_scope = prompt.replace(&corrected, &git(&["rev-parse", "HEAD"]));
    fs::write(repo.join(prompt_path), &out_of_scope).unwrap();
    assert!(select(&out_of_scope)
        .err()
        .unwrap()
        .contains("boundary rejected product path"));
    assert_eq!(
        [read(repo, &mirror).unwrap(), read(repo, &receipt).unwrap()],
        retained
    );
    drop(lease);
    fs::remove_file(repo.join(native_log)).unwrap();
    git(&["reset", "--hard", &sources.final_commit]);
    fs::write(repo.join(prompt_path), original_prompt).unwrap();
}

/// The adoption binding of the AUDIT finding: candidate digest, base commit, final commit,
/// contract digest and delta digest, in that order.
fn adoption_fields() -> [String; 5] {
    [
        "a".repeat(64),
        "b".repeat(40),
        "c".repeat(40),
        "d".repeat(64),
        "e".repeat(64),
    ]
}

const ADOPTION_REFUSAL: &str = "AUDIT requires one matching Recovery Adoption APPROVE finding";

fn audit_receipt(finding: &str) -> String {
    format!("### [task] 2026-11-19\n<!-- AUDIT_REVIEW: CLEAR -->\n{finding}")
}

/// An AUDIT that carries the accepted binding passes, so each refusal below differs from it in
/// exactly one respect.
fn check_adoption_refusal(finding: impl Fn(&str) -> String) {
    let accepted = adoption_fields().join(" ");
    assert_eq!(
        check_phase_verdict(
            "audit",
            &audit_receipt(&format!("Recovery Adoption: APPROVE {accepted}\n")),
            &accepted
        ),
        Ok(())
    );
    let refused = check_phase_verdict("audit", &audit_receipt(&finding(&accepted)), &accepted);
    assert_eq!(refused, Err(ADOPTION_REFUSAL.to_owned()));
}

fn check_zeroed_binding_field(index: usize) {
    check_adoption_refusal(|accepted| {
        let mut fields = adoption_fields();
        fields[index] = "0".repeat(fields[index].len());
        assert_ne!(fields.join(" "), accepted);
        format!("Recovery Adoption: APPROVE {}\n", fields.join(" "))
    });
}

#[test]
fn recovery_audit_without_an_adoption_finding_is_refused() {
    check_adoption_refusal(|_| String::new());
}

#[test]
fn recovery_audit_with_a_revise_finding_is_refused() {
    check_adoption_refusal(|accepted| format!("Recovery Adoption: REVISE {accepted}\n"));
}

#[test]
fn recovery_audit_with_a_wrong_candidate_digest_is_refused() {
    check_zeroed_binding_field(0);
}

#[test]
fn recovery_audit_with_a_wrong_base_commit_is_refused() {
    check_zeroed_binding_field(1);
}

#[test]
fn recovery_audit_with_a_wrong_final_commit_is_refused() {
    check_zeroed_binding_field(2);
}

#[test]
fn recovery_audit_with_a_wrong_contract_digest_is_refused() {
    check_zeroed_binding_field(3);
}

#[test]
fn recovery_audit_with_a_wrong_delta_digest_is_refused() {
    check_zeroed_binding_field(4);
}

fn task() -> String {
    format!("T-{:02}", 1)
}

const PRODUCT: &str = "docs/product.txt";
const PROMPT: &str = ".dev/plans/adoption.prompt.md";

/// A small repository whose base commit holds the product file and the prompt. It has no run, no
/// evidence store content and no executable, because the rules below read only Git state.
struct SmallRepo {
    _temp: tempfile::TempDir,
    repo: PathBuf,
    location: Location,
    base: String,
}

impl SmallRepo {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        let this = Self::init(&repo);
        Self {
            _temp: temp,
            repo: this.0,
            location: this.1,
            base: this.2,
        }
    }

    fn init(repo: &Path) -> (PathBuf, Location, String) {
        git_text(repo, &["init", "-q", "-b", "main"]).unwrap();
        for (key, value) in [
            ("user.name", "Fixture"),
            ("user.email", "fixture@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            git_text(repo, &["config", key, value]).unwrap();
        }
        fs::create_dir_all(repo.join(".dev/plans")).unwrap();
        fs::create_dir_all(repo.join("docs")).unwrap();
        fs::write(repo.join(".gitignore"), ".dev/pipeline/\n").unwrap();
        fs::write(repo.join(PROMPT), "# Plan\n").unwrap();
        fs::write(repo.join(PRODUCT), "base\n").unwrap();
        git_text(repo, &["add", "."]).unwrap();
        git_text(repo, &["commit", "-qm", "base"]).unwrap();
        let base = head(repo).unwrap();
        let location = Location::new(repo, Path::new(PROMPT), &task()).unwrap();
        (repo.to_path_buf(), location, base)
    }

    /// Commit `content` at `path` and return the new head.
    fn commit(&self, path: &str, content: &str) -> String {
        let file = self.repo.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
        git_text(&self.repo, &["add", "--", path]).unwrap();
        git_text(&self.repo, &["commit", "-qm", path]).unwrap();
        head(&self.repo).unwrap()
    }
}

fn allowlist() -> HashSet<String> {
    HashSet::from([PRODUCT.to_string()])
}

#[test]
fn a_dirty_product_file_blocks_the_recovery() {
    let fixture = SmallRepo::new();
    assert!(working_status(&fixture.location).unwrap().is_empty());
    fs::write(fixture.repo.join(PRODUCT), "dirty\n").unwrap();
    assert_eq!(
        working_status(&fixture.location).unwrap_err(),
        format!("recovery requires clean product files: {PRODUCT}")
    );
}

#[test]
fn a_dirty_workflow_file_does_not_block_the_recovery() {
    let fixture = SmallRepo::new();
    fs::write(fixture.repo.join(PROMPT), "# Plan\nchanged\n").unwrap();
    assert!(working_status(&fixture.location).is_ok());
}

#[test]
fn a_later_commit_on_a_recovered_task_file_is_refused() {
    let fixture = SmallRepo::new();
    let next = fixture.commit(PRODUCT, "next task\n");
    assert_eq!(
        verify_unchanged_task_paths(&fixture.location, &fixture.base, &next, &allowlist())
            .unwrap_err(),
        "Task Final Commit drift touches recovered task files"
    );
}

#[test]
fn a_later_commit_outside_the_task_files_is_accepted() {
    let fixture = SmallRepo::new();
    let next = fixture.commit("docs/other.txt", "other\n");
    verify_unchanged_task_paths(&fixture.location, &fixture.base, &next, &allowlist()).unwrap();
}

#[test]
fn a_commit_that_changes_only_workflow_files_has_no_product_delta() {
    let fixture = SmallRepo::new();
    let workflow = fixture.commit(PROMPT, "# Plan\nworkflow only\n");
    assert_eq!(
        delta(&fixture.location, &fixture.base, &workflow).unwrap_err(),
        "empty Git product delta"
    );
}

#[test]
fn a_commit_that_changes_the_product_file_has_one_delta_entry() {
    let fixture = SmallRepo::new();
    let product = fixture.commit(PRODUCT, "retained\n");
    let entries = delta(&fixture.location, &fixture.base, &product).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, PRODUCT);
    assert_eq!(entries[0].new_oid.len(), fixture.base.len());
}

#[test]
fn a_task_delta_with_a_path_outside_the_task_files_is_refused() {
    let fixture = SmallRepo::new();
    let sibling = fixture.commit(".dev/plans/adoption.md", "sibling plan\n");
    assert_eq!(
        task_delta(&fixture.location, &fixture.base, &sibling, &allowlist()).unwrap_err(),
        "ordinary boundary rejected product path: .dev/plans/adoption.md"
    );
}

#[test]
fn a_task_delta_inside_the_task_files_is_accepted() {
    let fixture = SmallRepo::new();
    let product = fixture.commit(PRODUCT, "retained\n");
    let entries = task_delta(&fixture.location, &fixture.base, &product, &allowlist()).unwrap();
    assert_eq!(entries.len(), 1);
}

fn log_name(executor: &str) -> String {
    format!(
        "0000000001-000000001-000001-{}-implement-{executor}.log",
        task()
    )
}

fn log_path(executor: &str) -> String {
    format!("logs/{}", log_name(executor))
}

/// Write a dispatch log whose header holds the given terminal state and exit code.
fn attempt_log(fixture: &SmallRepo, executor: &str, state: &str, exit_code: &str) {
    let log = format!(
        "GAL-DISPATCH-LOG v1\nexecutor: {executor}\nattempt_id: attempt-1\nroute_digest: sha256:{}\nsession_id: session-1\ngit_head: {}\ntask_id: {}\nphase: implement\nterminal_state: {state}\nexit_code: {exit_code}\n---STDOUT---\n---STDERR---\n",
        "a".repeat(64),
        &fixture.base[..7],
        task()
    );
    let path = fixture.repo.join(log_path(executor));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, log).unwrap();
}

fn attempt_error(fixture: &SmallRepo, state: &str, exit_code: &str) -> String {
    terminal_attempt(
        &fixture.location,
        Path::new(&log_path("codex")),
        state,
        exit_code,
        &fixture.base,
        &fixture.base,
    )
    .map(|_| ())
    .unwrap_err()
}

#[test]
fn a_log_of_another_terminal_state_is_not_a_routed_timeout_midrun_attempt() {
    let fixture = SmallRepo::new();
    attempt_log(&fixture, "codex", "completed", "0");
    assert_eq!(
        attempt_error(&fixture, "timeout-midrun", "none"),
        format!(
            "invalid routed timeout-midrun attempt: {}",
            log_name("codex")
        )
    );
}

#[test]
fn a_log_with_another_exit_code_is_not_a_routed_completed_attempt() {
    let fixture = SmallRepo::new();
    attempt_log(&fixture, "codex", "completed", "1");
    assert_eq!(
        attempt_error(&fixture, "completed", "0"),
        format!("invalid routed completed attempt: {}", log_name("codex"))
    );
}

#[test]
fn a_host_subagent_log_is_not_a_routed_attempt() {
    let fixture = SmallRepo::new();
    attempt_log(&fixture, "host-subagent", "completed", "0");
    let error = terminal_attempt(
        &fixture.location,
        Path::new(&log_path("host-subagent")),
        "completed",
        "0",
        &fixture.base,
        &fixture.base,
    )
    .map(|_| ())
    .unwrap_err();
    assert_eq!(
        error,
        format!(
            "invalid routed completed attempt: {}",
            log_name("host-subagent")
        )
    );
}

fn execution(binding: &str, path: &str, sha: &str) -> Execution {
    Execution {
        executable_path: path.into(),
        executable_sha256: sha.into(),
        execution_binding_sha256: binding.into(),
        preflight_sha256: "p".repeat(64),
        preflight_event: "event".into(),
    }
}

fn envelope(binding: &str, path: &str, sha: &str) -> pipeline::receipt::ReceiptEnvelope {
    pipeline::receipt::ReceiptEnvelope {
        binding_scope: "standalone".into(),
        execution_binding_sha256: binding.into(),
        executable_path: path.into(),
        executable_sha256: sha.into(),
        plan_scope: None,
        coordinator_path: None,
        success_handoff: None,
        rebind: None,
    }
}

#[test]
fn an_issuer_binding_that_matches_the_running_executable_is_accepted() {
    let issuer = execution("binding", "/repo/gal", "sha");
    check_issuer_binding(&issuer, &envelope("binding", "/repo/gal", "sha")).unwrap();
}

#[test]
fn an_issuer_binding_that_differs_from_the_running_executable_is_refused() {
    let issuer = execution("binding", "/repo/gal", "sha");
    for other in [
        envelope("other", "/repo/gal", "sha"),
        envelope("binding", "/other/gal", "sha"),
        envelope("binding", "/repo/gal", "other"),
    ] {
        assert_eq!(
            check_issuer_binding(&issuer, &other).unwrap_err(),
            "current executable does not own the preflight issuer binding"
        );
    }
}

fn attempt(id: &str) -> Attempt {
    Attempt {
        id: id.into(),
        log: format!("logs/{id}.log"),
        log_sha256: "l".repeat(64),
        started: 1,
        session: "session".into(),
        executor: "codex".into(),
        route_digest: format!("sha256:{}", "r".repeat(64)),
    }
}

fn sources() -> Sources {
    Sources {
        historical_run_id: "historical".into(),
        current_run_id: "current".into(),
        run_sha256: "a".repeat(64),
        historical_execution: execution("h", "/repo/old", "old"),
        issuer_execution: execution("i", "/repo/gal", "sha"),
        canonical_worktree: "/repo".into(),
        prompt_path: PROMPT.into(),
        scope: "adoption".into(),
        task: task(),
        contract_sha256: "c".repeat(64),
        original_base: "1".repeat(40),
        base_commit: "2".repeat(40),
        final_commit: "3".repeat(40),
        delta: Vec::new(),
        delta_sha256: "d".repeat(64),
        original_attempt: attempt("original"),
        retry_attempt: attempt("retry"),
        attempt_associations: BTreeMap::new(),
        receipt_sha256: "e".repeat(64),
        authorization_path: "authorization.md".into(),
        authorization_sha256: "f".repeat(64),
    }
}

#[test]
fn sources_that_equal_the_recorded_sources_are_unchanged() {
    let read = sources();
    check_sources_unchanged(&read, &read.value()).unwrap();
}

#[test]
fn sources_that_differ_from_the_recorded_sources_are_refused() {
    let recorded = sources();
    let mut read = sources();
    read.contract_sha256 = "0".repeat(64);
    assert_eq!(
        check_sources_unchanged(&read, &recorded.value()).unwrap_err(),
        "implementation recovery source evidence changed"
    );
}

#[test]
fn publishing_equal_bytes_again_keeps_the_stored_file() {
    let fixture = SmallRepo::new();
    let receipt = receipt_path();
    let relative = Path::new(&receipt);
    put(&fixture.repo, relative, b"receipt\n").unwrap();
    let before = fs::metadata(fixture.repo.join(relative))
        .unwrap()
        .modified()
        .unwrap();
    put(&fixture.repo, relative, b"receipt\n").unwrap();
    assert_eq!(fs::read(fixture.repo.join(relative)).unwrap(), b"receipt\n");
    assert_eq!(
        fs::metadata(fixture.repo.join(relative))
            .unwrap()
            .modified()
            .unwrap(),
        before
    );
}

#[test]
fn publishing_other_bytes_over_a_stored_file_is_refused() {
    let fixture = SmallRepo::new();
    let receipt = receipt_path();
    let relative = Path::new(&receipt);
    put(&fixture.repo, relative, b"receipt\n").unwrap();
    assert_eq!(
        put(&fixture.repo, relative, b"other\n").unwrap_err(),
        format!("conflicting immutable evidence: {}", relative.display())
    );
    assert_eq!(fs::read(fixture.repo.join(relative)).unwrap(), b"receipt\n");
}

fn receipt_path() -> String {
    format!(".dev/pipeline/adoption/{}/recovery.receipt.md", task())
}

fn receipt_record() -> Value {
    let mut value = sources().value();
    value["issuer_execution"] = sources().issuer_execution.value();
    json!({"version": 1, "mode": MODE, "sources": value})
}

#[test]
fn a_candidate_receipt_states_that_verification_is_pending() {
    let record = receipt_record();
    let receipt = recovery_receipt(CANDIDATE, &record).unwrap();
    assert!(
        receipt.contains("mode: implementation-recovery-candidate\n"),
        "{receipt}"
    );
    assert!(
        receipt.contains("outcome: verification-pending\n"),
        "{receipt}"
    );
    assert!(!receipt.contains("recovered-in-conversation"), "{receipt}");
}

#[test]
fn a_sealed_receipt_states_the_owner_adopted_mode_and_the_recovery() {
    let record = receipt_record();
    let candidate = recovery_receipt(CANDIDATE, &record).unwrap();
    let sealed = recovery_receipt(EVENT, &record).unwrap();
    assert!(sealed.contains(&format!("mode: {MODE}\n")), "{sealed}");
    assert!(
        sealed.contains("outcome: recovered-in-conversation\n"),
        "{sealed}"
    );
    assert!(sealed.contains(LIMITATION), "{sealed}");
    assert_ne!(candidate, sealed);
}
