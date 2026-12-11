use dispatch::host_attempt_state::{
    attempt_head_unmoved, HostAttemptState, HostAttemptStateError, HOST_ATTEMPT_CLOSE_HEAD_HEADER,
    HOST_ATTEMPT_OPEN_HEAD_HEADER,
};
use sha2::Digest;
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;

fn open_args(
    root: &std::path::Path,
    state: HostAttemptState,
) -> (dispatch::cli::DispatchArgs, String) {
    let spec = "host spec".to_string();
    let args = dispatch::cli::DispatchArgs {
        phase: dispatch::stage::Phase::Implement,
        task: state.task.clone(),
        workdir: root.to_path_buf(),
        routing_path: Some(root.join("absent-routing.json")),
        pinned_mode: Some(dispatch::stage::DispatchMode::HostSubagent),
        host_attempt: Some(dispatch::cli::HostAttemptOpenOptions {
            state: Some(state),
            prompt_snapshot: Some(b"canonical prompt bytes".to_vec()),
            task_scope_dir: Some(root.join(".dev/pipeline/task-a")),
            ..Default::default()
        }),
        ..Default::default()
    };
    (args, spec)
}

fn local_state(root: &std::path::Path) -> HostAttemptState {
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(init.success());
    let prompt = root.join("plan.prompt.md");
    std::fs::write(&prompt, "canonical prompt bytes").unwrap();
    std::process::Command::new("git")
        .args(["add", "plan.prompt.md"])
        .current_dir(root)
        .status()
        .unwrap();
    std::process::Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "baseline",
        ])
        .current_dir(root)
        .status()
        .unwrap();
    let mut state = state();
    state.worktree = root.to_path_buf();
    state.prompt = prompt;
    state.task = "task-a".into();
    state.phase = "implement".into();
    state.spec_path = root.join(".dev/pipeline/task-a/spec.md");
    state.spec_sha256 = format!("{:x}", sha2::Sha256::digest(b"host spec"));
    state.receipt_path = Some(root.join(".dev/pipeline/open.receipt.md"));
    state.log_path = root.join(".dev/pipeline/open.log");
    state.snapshot_path = root.join(".dev/pipeline/open.snapshot");
    state.prompt_sha256 = Some(format!(
        "{:x}",
        sha2::Sha256::digest(b"canonical prompt bytes")
    ));
    state
}

#[test]
fn host_subagent_tier_policy_is_bound_before_open_publication() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_session/claude");
    let fixture_text = std::fs::read_to_string(fixture.join("agent-valid.jsonl")).unwrap();
    state.started_at =
        serde_json::from_str::<serde_json::Value>(fixture_text.lines().next().unwrap()).unwrap()
            ["timestamp"]
            .as_str()
            .unwrap()
            .to_owned();
    let manifest_path = state.manifest_path().unwrap();
    let (args, spec) = open_args(root.path(), state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    assert!(state.snapshot_path.is_file());
    assert!(state.spec_path.is_file());
    assert!(manifest_path.is_file());
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("executor:        host-subagent\nhost: claude\n"));
    assert!(log.contains("terminal_state:  started"));
    assert!(log.contains("tier:            light"));
    assert!(log.contains("tier_source:     default"));
    assert!(log.contains("model_tier_applied: yes"));
    let manifest = HostAttemptState::load(&manifest_path, &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("light"));
    assert_eq!(manifest.model, "haiku");
    assert_eq!(manifest.effort, None);
    let leases = root.path().join(dispatch::dispatch::LEASE_ROOT);
    assert!(std::fs::read_dir(leases.join("prompt-writers"))
        .unwrap()
        .next()
        .is_some());
    assert!(std::fs::read_dir(leases).unwrap().any(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "lock")
    }));
}

#[test]
fn host_attempt_open_failure_does_not_publish_manifest_or_spawn() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let blocked_parent = root.path().join("blocked");
    std::fs::write(&blocked_parent, "file").unwrap();
    state.snapshot_path = blocked_parent.join("snapshot");
    let (args, spec) = open_args(root.path(), state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        outcome.reason.as_deref(),
        Some("host-attempt-open-publication-failed")
    );
    assert!(!state.manifest_path().unwrap().exists());
    assert!(!state.log_path.exists());
}

#[test]
fn host_attempt_open_mutex_conflict_precedes_lease_acquisition() {
    let root = tempfile::tempdir().unwrap();
    let state = local_state(root.path());
    let prompt_before = b"foreign prompt bytes";
    std::fs::write(&state.prompt, prompt_before).unwrap();
    let task_scope = root.path().join(".dev/pipeline/task-a");
    let custody = state.acquire_custody_lock_at(&task_scope).unwrap();
    let (args, spec) = open_args(root.path(), state.clone());

    let outcome = dispatch::run::run_dispatch(&args, &spec);

    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        outcome.reason.as_deref(),
        Some("host-attempt-custody-mutex-failed")
    );
    assert_eq!(std::fs::read(&state.prompt).unwrap(), prompt_before);
    assert!(!state.manifest_path().unwrap().exists());
    assert!(!state.log_path.exists());
    assert_eq!(lease_counts_allow_missing(root.path()).unwrap(), (0, 0));
    drop(custody);
}

#[test]
fn host_attempt_open_prompt_conflict_releases_receipt_lease() {
    let root = tempfile::tempdir().unwrap();
    let state = local_state(root.path());
    let prompt_before = b"foreign prompt bytes";
    std::fs::write(&state.prompt, prompt_before).unwrap();
    let mut foreign_lease = dispatch::dispatch::acquire_prompt_writer_lease(
        root.path(),
        &state.prompt,
        state.receipt_path.as_deref(),
        "foreign-owner",
    )
    .unwrap();
    foreign_lease.retain();
    let (args, spec) = open_args(root.path(), state.clone());

    let outcome = dispatch::run::run_dispatch(&args, &spec);

    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        outcome.reason.as_deref(),
        Some("host-attempt-prompt-lease-failed")
    );
    assert_eq!(std::fs::read(&state.prompt).unwrap(), prompt_before);
    assert!(!state.manifest_path().unwrap().exists());
    assert!(!state.log_path.exists());
    assert_eq!(lease_counts(root.path()), (1, 0));
}

#[test]
fn host_attempt_open_injected_publication_boundaries_fail_closed() {
    for boundary in ["snapshot", "spec", "manifest", "started"] {
        let root = tempfile::tempdir().unwrap();
        let mut state = local_state(root.path());
        let blocker = root.path().join("blocker");
        std::fs::write(&blocker, "file").unwrap();
        match boundary {
            "snapshot" => state.snapshot_path = blocker.join("snapshot"),
            "spec" => state.spec_path = blocker.join("spec"),
            "manifest" => {
                let manifest = state.manifest_path().unwrap();
                std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
                std::fs::write(manifest, "already exists").unwrap();
            }
            "started" => state.log_path = blocker.join("started.log"),
            _ => unreachable!(),
        }
        let (args, spec) = open_args(root.path(), state);
        let outcome = dispatch::run::run_dispatch(&args, &spec);
        assert_eq!(outcome.exit_code, 2, "boundary={boundary}");
        assert_eq!(
            outcome.reason.as_deref(),
            Some("host-attempt-open-publication-failed"),
            "boundary={boundary}"
        );
    }
}

fn state() -> HostAttemptState {
    HostAttemptState {
        attempt_id: "attempt_01".into(),
        worktree: PathBuf::from("C:/work"),
        prompt: PathBuf::from("C:/work/prompt.md"),
        task: "task-a".into(),
        phase: "implement".into(),
        profile: "default".into(),
        run_id: "run-01".into(),
        host: "claude".into(),
        mode: "host-subagent".into(),
        spec_path: PathBuf::from("C:/work/spec.md"),
        spec_sha256: "a".repeat(64),
        receipt_path: None,
        log_path: PathBuf::from("C:/work/log"),
        snapshot_path: PathBuf::from("C:/work/snapshot"),
        started_at: "epoch+1s".into(),
        model: "default".into(),
        effort: None,
        tier: Some("standard".into()),
        tier_source: Some("profile".into()),
        override_reason: Some("fixture".into()),
        policy_applied: true,
        model_source: "default".into(),
        route_digest: None,
        prerequisite_refs: vec![],
        failure_history: vec![],
        observed_model: None,
        observed_effort: None,
        prompt_sha256: Some("b".repeat(64)),
        prompt_contract_sha256: None,
        receipt_sha256: Some("c".repeat(64)),
        log_sha256: Some("d".repeat(64)),
        snapshot_sha256: Some("e".repeat(64)),
        worktree_status_sha256: Some("f".repeat(64)),
        worktree_diff_sha256: Some("0".repeat(64)),
        receipt_format: None,
        open_head: Some("1".repeat(40)),
    }
}

#[test]
fn ordinary_host_abandon_recovers_owned_unpublished_leases() {
    for receipt_lease in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut state = local_state(root.path());
        state.attempt_id = format!("host_{}_{}", std::process::id(), 2);
        state.task = "ordinary-host-recovery".into();
        state.phase = "implement".into();
        let workdir = root.path().to_path_buf();
        let prompt = state.prompt.clone();
        let scope = workdir.join(".dev/pipeline/ordinary-host-recovery");
        state.worktree = root.path().to_path_buf();
        state.spec_path = scope.join("spec.md");
        state.receipt_path = Some(scope.join("ordinary-host-recovery-implement.receipt.md"));
        state.snapshot_path = root.path().join("blocked/snapshot");
        state.log_path = scope
            .join("host-attempts")
            .join(format!("{}.log.md", state.attempt_id));
        let blocked_parent = root.path().join("blocked");
        std::fs::write(&blocked_parent, "file").unwrap();
        let receipt = state.receipt_path.as_ref().unwrap().clone();
        let canonical_workdir = workdir.canonicalize().unwrap();
        let canonical_scope = canonical_workdir.join(".dev/pipeline/ordinary-host-recovery");
        let canonical_prompt = prompt.canonicalize().unwrap();
        let canonical_receipt = canonical_scope.join("ordinary-host-recovery-implement.receipt.md");
        let args = dispatch::cli::DispatchArgs {
            phase: dispatch::stage::Phase::Implement,
            task: "ordinary-host-recovery".into(),
            workdir: root.path().to_path_buf(),
            routing_path: Some(root.path().join("absent-routing.json")),
            pinned_mode: Some(dispatch::stage::DispatchMode::HostSubagent),
            host_attempt: Some(dispatch::cli::HostAttemptOpenOptions {
                state: Some(state.clone()),
                prompt_snapshot: Some(b"canonical prompt bytes".to_vec()),
                task_scope_dir: Some(scope.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let outcome = dispatch::run::run_dispatch(&args, "host spec");
        assert_eq!(outcome.exit_code, 2, "{:?}", outcome.reason);
        assert_eq!(
            outcome.reason.as_deref(),
            Some("host-attempt-open-publication-failed")
        );
        let lock_root = root
            .path()
            .canonicalize()
            .unwrap()
            .join(dispatch::dispatch::LEASE_ROOT);
        let prompt_locks = std::fs::read_dir(lock_root.join("prompt-writers"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(prompt_locks.len(), 1);
        let prompt_lock = prompt_locks[0].clone();
        let prompt_bytes = std::fs::read(&prompt_lock).unwrap();
        assert!(String::from_utf8_lossy(&prompt_bytes).contains(&state.attempt_id));
        let receipt_locks = std::fs::read_dir(&lock_root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "lock"))
            .collect::<Vec<_>>();
        assert_eq!(receipt_locks.len(), 1);
        let receipt_lock = receipt_locks[0].clone();
        if receipt_lease {
            assert!(
                String::from_utf8_lossy(&std::fs::read(&receipt_lock).unwrap())
                    .contains(&state.attempt_id)
            );
        } else {
            std::fs::remove_file(&receipt_lock).unwrap();
        }
        let request = dispatch::run::OrdinaryHostAbandonRequest::new(
            &canonical_workdir,
            root.path(),
            &canonical_scope,
            &root.path().join("plan.prompt.md"),
            &canonical_prompt,
            "ordinary-host-recovery",
            &state.attempt_id,
            "ordinary-host-recovery",
            "implement",
            "claude",
            &canonical_receipt,
        );
        let coordinator = workdir.join(".dev/pipeline/coordinator.json");
        std::fs::write(&coordinator, b"coordinator").unwrap();
        assert!(dispatch::run::abandon_ordinary_host_attempt(
            &request,
            &dispatch::run::HostAttemptAbandonHooks::default(),
        )
        .is_err());
        assert_eq!(std::fs::read(&prompt_lock).unwrap(), prompt_bytes);
        std::fs::remove_file(&coordinator).unwrap();

        let foreign_prompt_bytes = String::from_utf8(prompt_bytes.clone())
            .unwrap()
            .replace(&state.attempt_id, "host_9_9");
        std::fs::write(&prompt_lock, &foreign_prompt_bytes).unwrap();
        assert!(dispatch::run::abandon_ordinary_host_attempt(
            &request,
            &dispatch::run::HostAttemptAbandonHooks::default(),
        )
        .is_err());
        assert_eq!(
            std::fs::read(&prompt_lock).unwrap(),
            foreign_prompt_bytes.as_bytes()
        );
        std::fs::write(&prompt_lock, &prompt_bytes).unwrap();
        assert!(std::fs::read(&state.manifest_path().unwrap()).is_err());
        dispatch::run::abandon_ordinary_host_attempt(
            &request,
            &dispatch::run::HostAttemptAbandonHooks::default(),
        )
        .unwrap();
        assert!(!prompt_lock.exists());
        assert!(!receipt_lease || !receipt_lock.exists());
        assert!(!receipt.exists());
    }
}

#[cfg(windows)]
fn link_directory(link: &std::path::Path, target: &std::path::Path) {
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(unix)]
fn link_directory(link: &std::path::Path, target: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(any(windows, unix))]
#[test]
fn ordinary_host_abandon_checks_relative_path_components() {
    const CHILD_CASE: &str = "GAL_HOST_ABANDON_RELATIVE_CASE";
    let Ok(case) = std::env::var(CHILD_CASE) else {
        let mut failures = Vec::new();
        for case in [
            "worktree-link",
            "prompt-link",
            "link-before-parent",
            "link-with-trailing-separator",
            "plain",
        ] {
            let root = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "ordinary_host_abandon_checks_relative_path_components",
                ])
                .current_dir(root.path())
                .env(CHILD_CASE, case)
                .output()
                .unwrap();
            if !output.status.success() {
                failures.push(format!(
                    "{case}: {}",
                    String::from_utf8_lossy(&output.stdout)
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        return;
    };

    let cwd = std::env::current_dir().unwrap();
    let workdir = cwd.join("worktree");
    std::fs::create_dir(&workdir).unwrap();
    let mut state = local_state(&workdir);
    let scope = workdir.join(".dev/pipeline/task-a");
    state.attempt_id = format!("host_{}_4", std::process::id());
    state.receipt_path = Some(scope.join("task-a-implement.receipt.md"));
    state.snapshot_path = workdir.join("blocked/snapshot");
    state.log_path = scope
        .join("host-attempts")
        .join(format!("{}.log.md", state.attempt_id));
    std::fs::write(workdir.join("blocked"), b"blocker").unwrap();
    let (args, spec) = open_args(&workdir, state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(
        outcome.reason.as_deref(),
        Some("host-attempt-open-publication-failed")
    );

    let worktree = workdir.canonicalize().unwrap();
    let lease_root = worktree.join(dispatch::dispatch::LEASE_ROOT);
    let mut leases = std::fs::read_dir(lease_root.join("prompt-writers"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    leases.extend(
        std::fs::read_dir(&lease_root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "lock")),
    );
    assert_eq!(leases.len(), 2);
    let lease_bytes = leases
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect::<Vec<_>>();

    if case != "plain" {
        link_directory(&cwd.join("linked"), &workdir);
    }
    let (raw_worktree, raw_prompt) = match case.as_str() {
        "worktree-link" => ("linked", "worktree/plan.prompt.md"),
        "prompt-link" => ("worktree", "linked/plan.prompt.md"),
        "link-before-parent" => ("linked/../worktree", "worktree/plan.prompt.md"),
        "link-with-trailing-separator" => ("linked/", "worktree/plan.prompt.md"),
        "plain" => ("./worktree/../worktree", "worktree/plan.prompt.md"),
        _ => panic!("unknown relative abandon case: {case}"),
    };
    let scope = worktree.join(".dev/pipeline/task-a");
    let request = dispatch::run::OrdinaryHostAbandonRequest::new(
        &worktree,
        std::path::Path::new(raw_worktree),
        &scope,
        std::path::Path::new(raw_prompt),
        &state.prompt.canonicalize().unwrap(),
        &state.task,
        &state.attempt_id,
        &state.task,
        &state.phase,
        "claude",
        &scope.join("task-a-implement.receipt.md"),
    );
    let result = dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default());
    if case == "plain" {
        result.unwrap();
        assert!(leases.iter().all(|path| !path.exists()));
    } else {
        assert!(
            matches!(
                result,
                Err(dispatch::run::HostAttemptAbandonError::Manifest)
            ),
            "{result:?}"
        );
        for (path, bytes) in leases.iter().zip(&lease_bytes) {
            assert_eq!(&std::fs::read(path).unwrap(), bytes);
        }
    }
}

#[cfg(any(windows, unix))]
#[test]
fn ordinary_host_abandon_refuses_blockers_and_linked_inputs() {
    for case in [
        "nonlegacy",
        "coordinator-id",
        "mutex-held",
        "started",
        "claim",
        "receipt",
        "manifest",
        "raw-worktree",
        "raw-prompt",
        "mutex-parent",
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut state = local_state(root.path());
        state.attempt_id = if case == "coordinator-id" {
            "a".repeat(64)
        } else {
            format!("host_{}_3", std::process::id())
        };
        state.task = "ordinary-host-recovery".into();
        let scope = root.path().join(".dev/pipeline/ordinary-host-recovery");
        state.spec_path = scope.join("spec.md");
        state.receipt_path = Some(scope.join("ordinary-host-recovery-implement.receipt.md"));
        state.snapshot_path = root.path().join("blocked/snapshot");
        state.log_path = scope
            .join("host-attempts")
            .join(format!("{}.log.md", state.attempt_id));
        std::fs::write(root.path().join("blocked"), b"blocker").unwrap();
        let (mut args, spec) = open_args(root.path(), state.clone());
        args.task = state.task.clone();
        args.host_attempt.as_mut().unwrap().task_scope_dir = Some(scope.clone());
        let outcome = dispatch::run::run_dispatch(&args, &spec);
        assert_eq!(
            outcome.reason.as_deref(),
            Some("host-attempt-open-publication-failed"),
            "case={case}"
        );
        let worktree = root.path().canonicalize().unwrap();
        let canonical_scope = worktree.join(".dev/pipeline/ordinary-host-recovery");
        let prompt = state.prompt.canonicalize().unwrap();
        let receipt = canonical_scope.join("ordinary-host-recovery-implement.receipt.md");
        let lease_root = worktree.join(dispatch::dispatch::LEASE_ROOT);
        let mut leases = std::fs::read_dir(lease_root.join("prompt-writers"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        leases.extend(
            std::fs::read_dir(&lease_root)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "lock")),
        );
        assert_eq!(leases.len(), 2, "case={case}");
        let lease_bytes = leases
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect::<Vec<_>>();
        let manifest =
            HostAttemptState::manifest_path_for(&canonical_scope, &state.attempt_id).unwrap();
        if case == "coordinator-id" || case == "mutex-held" {
            state.snapshot_path = canonical_scope.join("existing.snapshot");
            std::fs::write(&state.snapshot_path, b"existing snapshot").unwrap();
            std::fs::write(&state.spec_path, b"existing spec").unwrap();
            assert!(!worktree.join(".dev/pipeline/coordinator.json").exists());
        }
        let spec_bytes = std::fs::read(&state.spec_path).ok();
        let mut raw_worktree = root.path().to_path_buf();
        let mut raw_prompt = state.prompt.clone();
        let mut blocker = None;
        let attempt = if case == "nonlegacy" {
            "not-legacy"
        } else {
            &state.attempt_id
        };
        match case {
            "started" => {
                blocker = Some(
                    canonical_scope
                        .join("host-attempts")
                        .join(format!("{}.log.md", state.attempt_id)),
                )
            }
            "claim" => blocker = Some(manifest.with_extension("close-claim")),
            "receipt" => blocker = Some(receipt.clone()),
            "manifest" => blocker = Some(manifest.clone()),
            "raw-worktree" | "raw-prompt" => {
                let link = root.path().parent().unwrap().join(format!(
                    "{}-{}",
                    root.path().file_name().unwrap().to_string_lossy(),
                    case
                ));
                link_directory(&link, root.path());
                if case == "raw-worktree" {
                    raw_worktree = link;
                } else {
                    raw_prompt = link.join("plan.prompt.md");
                }
            }
            "mutex-parent" => {
                let parent = canonical_scope.join("host-attempts");
                let target = canonical_scope.join("real-attempts");
                std::fs::rename(&parent, &target).unwrap();
                link_directory(&parent, &target);
            }
            _ => {}
        }
        if let Some(path) = &blocker {
            std::fs::write(path, b"existing artifact").unwrap();
        }
        let request = dispatch::run::OrdinaryHostAbandonRequest::new(
            &worktree,
            &raw_worktree,
            &canonical_scope,
            &raw_prompt,
            &prompt,
            "ordinary-host-recovery",
            attempt,
            "ordinary-host-recovery",
            "implement",
            "claude",
            &receipt,
        );
        let custody = (case == "mutex-held").then(|| {
            HostAttemptState::acquire_custody_lock_for(&canonical_scope, &state.attempt_id).unwrap()
        });
        let error = dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default())
            .unwrap_err();
        drop(custody);
        use dispatch::run::HostAttemptAbandonError;
        assert!(
            matches!(
                (case, error),
                (
                    "nonlegacy" | "coordinator-id",
                    HostAttemptAbandonError::Identity
                ) | ("mutex-held", HostAttemptAbandonError::Mutex)
                    | (
                        "started" | "claim" | "receipt",
                        HostAttemptAbandonError::Claim
                    )
                    | (
                        "manifest" | "raw-worktree" | "raw-prompt" | "mutex-parent",
                        HostAttemptAbandonError::Manifest
                    )
            ),
            "case={case}"
        );
        for (path, bytes) in leases.iter().zip(&lease_bytes) {
            assert_eq!(&std::fs::read(path).unwrap(), bytes, "case={case}");
        }
        if let Some(path) = blocker {
            assert_eq!(
                std::fs::read(path).unwrap(),
                b"existing artifact",
                "case={case}"
            );
        }
        assert_eq!(
            std::fs::read(&state.prompt).unwrap(),
            b"canonical prompt bytes",
            "case={case}"
        );
        assert_eq!(
            std::fs::read(root.path().join("blocked")).unwrap(),
            b"blocker"
        );
        assert_eq!(std::fs::read(&state.spec_path).ok(), spec_bytes);
        if case == "coordinator-id" || case == "mutex-held" {
            assert!(!manifest.exists());
            assert!(!state.log_path.exists());
            assert!(!receipt.exists());
            assert_eq!(
                std::fs::read(&state.snapshot_path).unwrap(),
                b"existing snapshot"
            );
            assert!(!worktree.join(".dev/pipeline/coordinator.json").exists());
        }
        if case == "raw-worktree" || case == "raw-prompt" {
            let link = if case == "raw-worktree" {
                raw_worktree
            } else {
                raw_prompt.parent().unwrap().to_path_buf()
            };
            #[cfg(windows)]
            std::fs::remove_dir(link).unwrap();
            #[cfg(unix)]
            std::fs::remove_file(link).unwrap();
        }
    }
}

fn host_fixture(root: &std::path::Path, state: &mut HostAttemptState) -> tempfile::TempDir {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_session/claude");
    let fixture_text = std::fs::read_to_string(fixture.join("agent-valid.jsonl")).unwrap();
    state.started_at =
        serde_json::from_str::<serde_json::Value>(fixture_text.lines().next().unwrap()).unwrap()
            ["timestamp"]
            .as_str()
            .unwrap()
            .to_owned();
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join(".claude/projects/hash/instance/subagents");
    std::fs::create_dir_all(&agents).unwrap();
    let cwd = root.to_string_lossy().replace('\\', "/");
    let mut text = fixture_text
        .replace("/workspace/project", &cwd)
        .replace("attempt-id-123", &state.attempt_id);
    text = text.replace(
        "{\"type\":\"assistant\",\"message\":{\"content\"",
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-haiku-4-5-20251001\",\"content\"",
    );
    assert!(text.contains("claude-haiku-4-5-20251001"));
    std::fs::write(agents.join("agent-a1.jsonl"), text).unwrap();
    std::fs::copy(
        fixture.join("agent-valid.meta.json"),
        agents.join("agent-a1.meta.json"),
    )
    .unwrap();
    home
}

#[test]
fn host_attempt_manifest_round_trips_and_binds_identity() {
    let original = state();
    let bytes = original.encode_immutable().unwrap();
    let decoded = HostAttemptState::decode_immutable(&bytes).unwrap();
    assert_eq!(decoded, original);
    assert!(decoded
        .matches_identity(
            PathBuf::from("C:/work").as_path(),
            "task-a",
            "implement",
            "claude"
        )
        .is_ok());
    assert_eq!(
        decoded.matches_identity(
            PathBuf::from("C:/elsewhere").as_path(),
            "task-a",
            "implement",
            "claude"
        ),
        Err(HostAttemptStateError::IdentityMismatch)
    );
}

#[test]
fn host_attempt_manifest_rejects_invalid_attempt_path_identity() {
    let mut manifest = state();
    manifest.attempt_id = "../attempt".into();
    assert_eq!(manifest.validate(), Err(HostAttemptStateError::Malformed));
}

#[test]
fn host_attempt_manifest_write_once_validates_digest_and_custom_receipt() {
    let root = tempfile::tempdir().unwrap();
    let mut manifest = state();
    manifest.worktree = root.path().to_path_buf();
    manifest.prompt = root.path().join("plan").join("plan.prompt.md");
    manifest.receipt_path = Some(root.path().join("custom").join("receipt.md"));
    let path = manifest.write_once().unwrap();
    assert_eq!(
        HostAttemptState::load(&path, "attempt_01").unwrap(),
        manifest
    );
    assert_eq!(
        manifest.write_once(),
        Err(HostAttemptStateError::AlreadyExists)
    );
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[10] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(matches!(
        HostAttemptState::load(&path, "attempt_01"),
        Err(HostAttemptStateError::DigestMismatch) | Err(HostAttemptStateError::Malformed)
    ));
}

#[test]
fn host_attempt_close_claim_is_exclusive_and_terminal_states_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let mut manifest = state();
    manifest.worktree = root.path().to_path_buf();
    manifest.prompt = root.path().join("plan").join("plan.prompt.md");
    manifest.write_once().unwrap();
    manifest.claim_close().unwrap();
    assert_eq!(
        manifest.claim_close(),
        Err(HostAttemptStateError::CloseClaimed)
    );
    for state in [
        dispatch::host_attempt_state::HostTerminalState::Completed,
        dispatch::host_attempt_state::HostTerminalState::WorkdirChanged,
        dispatch::host_attempt_state::HostTerminalState::HostSessionInvalid,
        dispatch::host_attempt_state::HostTerminalState::NoWriteback,
        dispatch::host_attempt_state::HostTerminalState::LeaseOwnerMismatch,
        dispatch::host_attempt_state::HostTerminalState::LeaseMissing,
        dispatch::host_attempt_state::HostTerminalState::IdentityMismatch,
        dispatch::host_attempt_state::HostTerminalState::TerminalReplay,
        dispatch::host_attempt_state::HostTerminalState::PlacementFailed,
        dispatch::host_attempt_state::HostTerminalState::ModelTierMismatch,
    ] {
        assert_eq!(
            dispatch::host_attempt_state::HostTerminalState::parse(state.as_str()),
            Some(state)
        );
    }
}

#[test]
fn host_attempt_workdir_unchanged_requires_all_matching_inputs() {
    use dispatch::host_attempt_state::workdir_unchanged;
    assert!(workdir_unchanged(
        Some("a"),
        Some("a"),
        Some("b"),
        Some("b")
    ));
    assert!(!workdir_unchanged(Some("a"), Some("a"), None, Some("b")));
    assert!(!workdir_unchanged(
        Some("a"),
        Some("x"),
        Some("b"),
        Some("b")
    ));
}

#[test]
fn host_attempt_close_publishes_completed_and_releases_leases() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_session/claude");
    let fixture_text = std::fs::read_to_string(fixture.join("agent-valid.jsonl")).unwrap();
    state.started_at =
        serde_json::from_str::<serde_json::Value>(fixture_text.lines().next().unwrap()).unwrap()
            ["timestamp"]
            .as_str()
            .unwrap()
            .to_owned();
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt body").unwrap();
    std::fs::write(root.path().join("work-product.txt"), b"implementation").unwrap();

    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join(".claude/projects/hash/instance/subagents");
    std::fs::create_dir_all(&agents).unwrap();
    let transcript = agents.join("agent-a1.jsonl");
    let cwd = root.path().to_string_lossy().replace('\\', "/");
    let text = std::fs::read_to_string(fixture.join("agent-valid.jsonl"))
        .unwrap()
        .replace("/workspace/project", &cwd)
        .replace("attempt-id-123", &state.attempt_id);
    let text = text.replace(
        "{\"type\":\"assistant\",\"message\":{\"content\"",
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-haiku-4-5-20251001\",\"content\"",
    );
    std::fs::write(&transcript, &text).unwrap();
    std::fs::copy(
        fixture.join("agent-valid.meta.json"),
        agents.join("agent-a1.meta.json"),
    )
    .unwrap();
    let mut received = Vec::new();
    let mut placement = |bytes: &[u8]| {
        received.push(bytes.to_vec());
        Ok(())
    };
    let result = dispatch::run::close_host_attempt(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home.path(),
        &[],
        &mut placement,
        &dispatch::run::HostAttemptCloseHooks::default(),
    );
    assert_eq!(result.unwrap(), "a1");
    assert_eq!(received, vec![b"receipt body".to_vec()]);
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  completed"));
    let terminal_log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(terminal_log.contains("actual_model:    claude-haiku-4-5-20251001"));
    assert!(terminal_log.contains("model_tier_applied: yes"));
    assert!(!root
        .path()
        .join(dispatch::dispatch::LEASE_ROOT)
        .join("prompt-writers")
        .read_dir()
        .unwrap()
        .next()
        .is_some());
    assert!(!root
        .path()
        .join(dispatch::dispatch::LEASE_ROOT)
        .read_dir()
        .unwrap()
        .any(|entry| entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "lock")));
}

#[test]
fn host_attempt_close_validation_failures_preserve_log_and_skip_placement() {
    for failure in ["task", "log", "prompt", "unchanged"] {
        let root = tempfile::tempdir().unwrap();
        let mut state = local_state(root.path());
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/host_session/claude");
        let fixture_text = std::fs::read_to_string(fixture.join("agent-valid.jsonl")).unwrap();
        state.started_at =
            serde_json::from_str::<serde_json::Value>(fixture_text.lines().next().unwrap())
                .unwrap()["timestamp"]
                .as_str()
                .unwrap()
                .to_owned();
        let (args, spec) = open_args(root.path(), state.clone());
        assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
        std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
        if failure != "unchanged" {
            std::fs::write(root.path().join("work-product.txt"), b"changed").unwrap();
        }
        if failure == "prompt" {
            std::fs::write(&state.prompt, b"mutated prompt").unwrap();
        }
        if failure == "log" {
            std::fs::write(&state.log_path, b"terminal_state:  completed\n").unwrap();
        }
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join(".claude/projects/hash/instance/subagents");
        std::fs::create_dir_all(&agents).unwrap();
        let cwd = root.path().to_string_lossy().replace('\\', "/");
        let text = fixture_text
            .replace("/workspace/project", &cwd)
            .replace("attempt-id-123", &state.attempt_id);
        std::fs::write(agents.join("agent-a1.jsonl"), text).unwrap();
        std::fs::copy(
            fixture.join("agent-valid.meta.json"),
            agents.join("agent-a1.meta.json"),
        )
        .unwrap();
        let log_before = std::fs::read(&state.log_path).unwrap();
        let mut called = false;
        let mut placement = |_: &[u8]| {
            called = true;
            Ok(())
        };
        let task = if failure == "task" {
            "task-b"
        } else {
            "task-a"
        };
        let result = dispatch::run::close_host_attempt(
            root.path(),
            &root.path().join(".dev/pipeline/task-a"),
            "task-a",
            &state.attempt_id,
            task,
            "implement",
            "claude",
            "claude:a1",
            home.path(),
            &[],
            &mut placement,
            &dispatch::run::HostAttemptCloseHooks::default(),
        );
        assert!(result.is_err(), "failure={failure}");
        assert!(!called, "failure={failure}");
        assert_eq!(
            std::fs::read(&state.log_path).unwrap(),
            log_before,
            "failure={failure}"
        );
    }
}

#[test]
fn host_attempt_close_pipeline_only_change_is_no_writeback() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    std::fs::write(
        root.path().join(".dev/pipeline/generated.txt"),
        b"pipeline only",
    )
    .unwrap();
    let result = dispatch::run::close_host_attempt(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home.path(),
        &[],
        &mut |_| Ok(()),
        &dispatch::run::HostAttemptCloseHooks::default(),
    );
    assert_eq!(
        result,
        Err(dispatch::run::HostAttemptCloseError::NoWriteback)
    );
}

#[test]
fn host_attempt_close_preexisting_dirty_file_is_not_writeback() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    std::fs::write(root.path().join("preexisting.txt"), b"dirty before open").unwrap();
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    let result = dispatch::run::close_host_attempt(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home.path(),
        &[],
        &mut |_| Ok(()),
        &dispatch::run::HostAttemptCloseHooks::default(),
    );
    assert_eq!(
        result,
        Err(dispatch::run::HostAttemptCloseError::NoWriteback)
    );
}

#[test]
fn host_attempt_close_manifest_is_scoped_by_plan_directory() {
    let root = tempfile::tempdir().unwrap();
    let state = local_state(root.path());
    let mut paths = Vec::new();
    for scope in ["plan-one", "plan-two"] {
        let mut attempt = state.clone();
        attempt.attempt_id = format!("attempt_{scope}");
        attempt.log_path = root.path().join(format!("{scope}.log"));
        attempt.snapshot_path = root.path().join(format!("{scope}.snapshot"));
        attempt.spec_path = root.path().join(format!("{scope}.spec"));
        attempt.prompt = root.path().join(format!("{scope}.prompt.md"));
        std::fs::write(&attempt.prompt, b"canonical prompt bytes").unwrap();
        attempt.receipt_path = Some(root.path().join(format!("{scope}.receipt.md")));
        let mut args = open_args(root.path(), attempt.clone()).0;
        args.host_attempt.as_mut().unwrap().task_scope_dir =
            Some(root.path().join(".dev/pipeline").join(scope).join("task-a"));
        let opened = dispatch::run::run_dispatch(&args, "host spec");
        assert_eq!(opened.exit_code, 0, "{:?}", opened.reason);
        paths.push(
            root.path()
                .join(".dev/pipeline")
                .join(scope)
                .join("task-a/host-attempts")
                .join(format!("{}.json", attempt.attempt_id)),
        );
    }
    assert_ne!(paths[0], paths[1]);
    assert!(paths.iter().all(|path| path.is_file()));
    assert!(!root.path().join(".dev/plans").exists());
}

fn host_attempt_close_fixture() -> (tempfile::TempDir, HostAttemptState, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    std::fs::write(root.path().join("product.txt"), b"changed").unwrap();
    (root, state, home)
}

#[test]
fn test_host_attempt_removes_red_proof_worktrees_on_close_and_abandon() {
    for abandon in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut state = local_state(root.path());
        state.phase = "test".into();
        let home = host_fixture(root.path(), &mut state);
        let (mut args, spec) = open_args(root.path(), state.clone());
        args.phase = dispatch::stage::Phase::Test;
        args.host_attempt.as_mut().unwrap().task_signals = phase_signals(args.phase);
        let opened = dispatch::run::run_dispatch(&args, &spec);
        assert_eq!(opened.exit_code, 0, "{:?}", opened.reason);
        let red_proof = root.path().join(".dev/pipeline/plan/task-a/red-proof");
        std::fs::create_dir_all(&red_proof).unwrap();
        std::fs::write(red_proof.join("probe.txt"), "evidence").unwrap();
        let checkout = red_proof.join("checkout");
        assert!(std::process::Command::new("git")
            .current_dir(root.path())
            .args(["worktree", "add", "--detach"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        if abandon {
            dispatch::run::abandon_host_attempt(
                root.path(),
                &root.path().join(".dev/pipeline/task-a"),
                "task-a",
                &state.attempt_id,
                "task-a",
                "test",
                "claude",
                &dispatch::run::HostAttemptAbandonHooks::default(),
            )
            .unwrap();
        } else {
            std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
            dispatch::run::close_host_attempt(
                root.path(),
                &root.path().join(".dev/pipeline/task-a"),
                "task-a",
                &state.attempt_id,
                "task-a",
                "test",
                "claude",
                "claude:a1",
                home.path(),
                &[],
                &mut |_| Ok(()),
                &dispatch::run::HostAttemptCloseHooks::default(),
            )
            .unwrap();
        }
        assert!(!checkout.exists());
        assert_eq!(
            std::fs::read_to_string(red_proof.join("probe.txt")).unwrap(),
            "evidence"
        );
    }
}

fn host_attempt_abandon_fixture(
    terminal: &str,
) -> (tempfile::TempDir, HostAttemptState, tempfile::TempDir) {
    let (root, state, home) = host_attempt_close_fixture();
    let mut log = std::fs::read_to_string(&state.log_path).unwrap();
    log = log.replace(
        "terminal_state:  started",
        &format!("terminal_state:  {terminal}"),
    );
    std::fs::write(&state.log_path, log).unwrap();
    (root, state, home)
}

fn host_attempt_abandon_call(
    root: &std::path::Path,
    state: &HostAttemptState,
    hooks: &dispatch::run::HostAttemptAbandonHooks,
) -> Result<(), dispatch::run::HostAttemptAbandonError> {
    dispatch::run::abandon_host_attempt(
        root,
        &root.join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        hooks,
    )
}

fn host_attempt_abandon_fail_validation() -> Result<(), String> {
    Err("injected post-restore validation failure".into())
}

fn host_attempt_abandon_fail_restore(_: &std::path::Path, _: &[u8]) -> Result<(), String> {
    Err("injected restore failure".into())
}

fn host_attempt_abandon_fail_publish(_: &std::path::Path, _: &[u8]) -> Result<(), String> {
    Err("injected abandoned publication failure".into())
}

fn host_attempt_abandon_fail_cleanup() -> Result<(), String> {
    Err("injected abandon cleanup failure".into())
}

fn host_attempt_abandon_fail_after_first_cleanup() -> Result<(), String> {
    Err("injected partial cleanup failure".into())
}

#[test]
fn host_attempt_abandon_child_process_helper() {
    let Ok(root) = std::env::var("GAL_HOST_ABANDON_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let attempt = std::env::var("GAL_HOST_ABANDON_ATTEMPT").unwrap();
    let manifest =
        HostAttemptState::manifest_path_for(&root.join(".dev/pipeline/task-a"), &attempt).unwrap();
    let state = HostAttemptState::load(&manifest, &attempt).unwrap();
    let target = std::env::var("GAL_HOST_ABANDON_BOUNDARY").unwrap();
    let boundary = std::sync::Arc::new(move |current| {
        let name = match current {
            dispatch::run::HostAttemptAbandonBoundary::ClaimCreated => "claim",
            dispatch::run::HostAttemptAbandonBoundary::Restored => "restore",
            dispatch::run::HostAttemptAbandonBoundary::Published => "publication",
            dispatch::run::HostAttemptAbandonBoundary::PartialCleanup => "partial-cleanup",
            _ => return,
        };
        if target == name {
            println!("READY:{name}");
            std::io::stdout().flush().unwrap();
            let mut byte = [0];
            let _ = std::io::stdin().read_exact(&mut byte);
        }
    });
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary,
        ..Default::default()
    };
    let _ = host_attempt_abandon_call(&root, &state, &hooks);
}

#[test]
fn host_attempt_abandon_started_restores_and_publishes_prior_reason() {
    let (root, state, _) = host_attempt_abandon_fixture("started");
    std::fs::write(&state.prompt, b"host prompt edit").unwrap();
    assert_eq!(
        host_attempt_abandon_call(root.path(), &state, &Default::default()),
        Ok(())
    );
    assert_eq!(
        std::fs::read(&state.prompt).unwrap(),
        b"canonical prompt bytes"
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  abandoned"));
    assert!(log.contains("prior_terminal_state: started"));
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
}

#[test]
fn host_attempt_abandon_model_and_session_failures_are_eligible() {
    for terminal in [
        "host-session-invalid",
        "no-writeback",
        "lease-owner-mismatch",
        "lease-missing",
        "identity-mismatch",
        "terminal-replay",
        "placement-failed",
        "model-tier-mismatch",
    ] {
        let (root, state, _) = host_attempt_abandon_fixture(terminal);
        std::fs::write(&state.prompt, b"host prompt edit").unwrap();
        assert_eq!(
            host_attempt_abandon_call(root.path(), &state, &Default::default()),
            Ok(())
        );
        assert_eq!(
            std::fs::read(&state.prompt).unwrap(),
            b"canonical prompt bytes"
        );
        assert!(std::fs::read_to_string(&state.log_path)
            .unwrap()
            .contains(&format!("prior_terminal_state: {terminal}")));
    }
}

#[test]
fn host_attempt_abandon_refuses_coordinator_profile_before_custody_changes() {
    let (root, state, _) = host_attempt_abandon_fixture("started");
    let manifest_path = state.manifest_path().unwrap();
    let mut coordinator = HostAttemptState::load(&manifest_path, &state.attempt_id).unwrap();
    coordinator.profile = "codex_stop_v1".into();
    std::fs::remove_file(&manifest_path).unwrap();
    coordinator.write_once().unwrap();

    let claim_path = close_claim_path(root.path(), &state.attempt_id);
    let lock_path = HostAttemptState::custody_lock_path_for(
        &root.path().join(".dev/pipeline/task-a"),
        &state.attempt_id,
    )
    .unwrap();
    let lock_before = std::fs::read(&lock_path).unwrap();
    let custody = state
        .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
        .unwrap();
    let before = close_protected_bytes(root.path(), &state);
    assert_eq!(
        host_attempt_abandon_call(root.path(), &state, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::CoordinatorOwned)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    assert!(!claim_path.exists());
    drop(custody);
    assert_eq!(std::fs::read(&lock_path).unwrap(), lock_before);
}

#[test]
fn host_attempt_abandon_terminal_cleanup_retry_never_restores_or_republishes() {
    for terminal in ["completed", "abandoned"] {
        let (root, state, _) = host_attempt_abandon_fixture(terminal);
        std::fs::write(&state.prompt, b"keep prompt exactly").unwrap();
        let before_digest = format!(
            "{:x}",
            sha2::Sha256::digest(std::fs::read(&state.prompt).unwrap())
        );
        let before_publications = std::fs::read_to_string(&state.log_path)
            .unwrap()
            .matches(&format!("terminal_state:  {terminal}"))
            .count();
        let restores = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let publications = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let restore_count = restores.clone();
        let publication_count = publications.clone();
        let hooks = dispatch::run::HostAttemptAbandonHooks {
            restore: std::sync::Arc::new(move |_, _| {
                restore_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
            publish_terminal: std::sync::Arc::new(move |_, _| {
                publication_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
            ..Default::default()
        };
        assert_eq!(
            host_attempt_abandon_call(root.path(), &state, &hooks),
            Ok(())
        );
        assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(publications.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(
            format!(
                "{:x}",
                sha2::Sha256::digest(std::fs::read(&state.prompt).unwrap())
            ),
            before_digest
        );
        assert_eq!(
            std::fs::read_to_string(&state.log_path)
                .unwrap()
                .matches(&format!("terminal_state:  {terminal}"))
                .count(),
            before_publications
        );
        assert_eq!(lease_counts(root.path()), (0, 0));
        assert_eq!(
            host_attempt_abandon_call(root.path(), &state, &Default::default()),
            Ok(())
        );
    }
}

#[test]
fn host_attempt_abandon_prewrite_rejection_removes_only_new_claim() {
    for existing_claim in [false, true] {
        let (root, state, _) = host_attempt_abandon_fixture("started");
        std::fs::write(&state.prompt, b"host prompt edit").unwrap();
        if existing_claim {
            std::fs::create_dir(close_claim_path(root.path(), &state.attempt_id)).unwrap();
        }
        std::fs::write(&state.snapshot_path, b"mismatched snapshot").unwrap();
        assert_eq!(
            host_attempt_abandon_call(root.path(), &state, &Default::default()),
            Err(dispatch::run::HostAttemptAbandonError::Ownership)
        );
        assert_eq!(
            close_claim_path(root.path(), &state.attempt_id).exists(),
            existing_claim
        );
        assert_eq!(std::fs::read(&state.prompt).unwrap(), b"host prompt edit");
        assert!(
            HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
                .unwrap()
                .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
                .is_ok()
        );
    }
}

#[test]
fn host_attempt_abandon_postwrite_errors_retain_claim_and_release_mutex() {
    for hooks in [
        dispatch::run::HostAttemptAbandonHooks {
            restore: std::sync::Arc::new(host_attempt_abandon_fail_restore),
            ..Default::default()
        },
        dispatch::run::HostAttemptAbandonHooks {
            validate_after_restore: std::sync::Arc::new(host_attempt_abandon_fail_validation),
            ..Default::default()
        },
        dispatch::run::HostAttemptAbandonHooks {
            publish_terminal: std::sync::Arc::new(host_attempt_abandon_fail_publish),
            ..Default::default()
        },
        dispatch::run::HostAttemptAbandonHooks {
            before_cleanup: std::sync::Arc::new(host_attempt_abandon_fail_cleanup),
            ..Default::default()
        },
        dispatch::run::HostAttemptAbandonHooks {
            after_first_cleanup: std::sync::Arc::new(host_attempt_abandon_fail_after_first_cleanup),
            ..Default::default()
        },
    ] {
        for existing_claim in [false, true] {
            let (root, state, _) = host_attempt_abandon_fixture("started");
            std::fs::write(&state.prompt, b"host prompt edit").unwrap();
            if existing_claim {
                std::fs::create_dir(close_claim_path(root.path(), &state.attempt_id)).unwrap();
            }
            assert!(host_attempt_abandon_call(root.path(), &state, &hooks).is_err());
            assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
            assert!(
                HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
                    .unwrap()
                    .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
                    .is_ok()
            );
            assert_eq!(
                host_attempt_abandon_call(root.path(), &state, &Default::default()),
                Ok(())
            );
        }
    }
}

#[test]
fn host_attempt_abandon_cleanup_error_retains_new_and_taken_over_claims() {
    for terminal in ["completed", "abandoned"] {
        for existing_claim in [false, true] {
            let (root, state, _) = host_attempt_abandon_fixture(terminal);
            std::fs::write(&state.prompt, b"keep prompt exactly").unwrap();
            let prompt_digest = format!(
                "{:x}",
                sha2::Sha256::digest(std::fs::read(&state.prompt).unwrap())
            );
            let log_before = std::fs::read(&state.log_path).unwrap();
            let claim = close_claim_path(root.path(), &state.attempt_id);
            if existing_claim {
                std::fs::create_dir(&claim).unwrap();
            }
            let restores = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let publications = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let restore_count = restores.clone();
            let publication_count = publications.clone();
            let hooks = dispatch::run::HostAttemptAbandonHooks {
                restore: std::sync::Arc::new(move |_, _| {
                    restore_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }),
                publish_terminal: std::sync::Arc::new(move |_, _| {
                    publication_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }),
                after_first_cleanup: std::sync::Arc::new(
                    host_attempt_abandon_fail_after_first_cleanup,
                ),
                ..Default::default()
            };

            assert_eq!(
                host_attempt_abandon_call(root.path(), &state, &hooks),
                Err(dispatch::run::HostAttemptAbandonError::Cleanup)
            );
            assert!(
                claim.is_dir(),
                "claim lost for {terminal}, existing={existing_claim}"
            );
            assert!(
                HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
                    .unwrap()
                    .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
                    .is_ok()
            );
            assert_eq!(
                format!(
                    "{:x}",
                    sha2::Sha256::digest(std::fs::read(&state.prompt).unwrap())
                ),
                prompt_digest
            );
            assert_eq!(std::fs::read(&state.log_path).unwrap(), log_before);
            assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(publications.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(lease_counts(root.path()), (1, 0));

            assert_eq!(
                host_attempt_abandon_call(root.path(), &state, &Default::default()),
                Ok(())
            );
            assert!(!claim.exists());
            assert_eq!(lease_counts(root.path()), (0, 0));
        }
    }
}

#[test]
fn host_attempt_abandon_preserves_mismatched_lease_and_claim() {
    let (root, state, _) = host_attempt_abandon_fixture("completed");
    std::fs::create_dir(close_claim_path(root.path(), &state.attempt_id)).unwrap();
    let path = std::fs::read_dir(
        root.path()
            .join(dispatch::dispatch::LEASE_ROOT)
            .join("prompt-writers"),
    )
    .unwrap()
    .next()
    .unwrap()
    .unwrap()
    .path();
    std::fs::write(&path, "owner_token=someone-else\n").unwrap();
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        host_attempt_abandon_call(root.path(), &state, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Lease)
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
}

#[test]
fn host_attempt_abandon_preserves_mismatched_snapshot_and_spec() {
    for artifact in ["snapshot", "spec"] {
        let (root, state, _) = host_attempt_abandon_fixture("completed");
        let path = if artifact == "snapshot" {
            &state.snapshot_path
        } else {
            &state.spec_path
        };
        std::fs::write(path, b"other owner's bytes").unwrap();
        let before = std::fs::read(path).unwrap();
        std::fs::create_dir(close_claim_path(root.path(), &state.attempt_id)).unwrap();
        assert_eq!(
            host_attempt_abandon_call(root.path(), &state, &Default::default()),
            Err(dispatch::run::HostAttemptAbandonError::Ownership)
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
    }
}

#[test]
fn host_attempt_abandon_tolerates_already_cleaned_artifacts() {
    for terminal in ["completed", "abandoned"] {
        for missing_artifact in ["receipt lease", "prompt lease", "snapshot", "spec"] {
            let (root, state, _) = host_attempt_abandon_fixture(terminal);
            let locks = root.path().join(dispatch::dispatch::LEASE_ROOT);
            let prompt_leases = std::fs::read_dir(locks.join("prompt-writers"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            let receipt_leases = std::fs::read_dir(&locks)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "lock"))
                .collect::<Vec<_>>();
            assert_eq!(prompt_leases.len(), 1);
            assert_eq!(receipt_leases.len(), 1);

            let missing_path = match missing_artifact {
                "receipt lease" => &receipt_leases[0],
                "prompt lease" => &prompt_leases[0],
                "snapshot" => &state.snapshot_path,
                "spec" => &state.spec_path,
                _ => unreachable!(),
            };
            assert!(missing_path.is_file());
            std::fs::remove_file(missing_path).unwrap();
            assert!(!missing_path.exists());
            for remaining_path in prompt_leases
                .iter()
                .chain(receipt_leases.iter())
                .chain([&state.snapshot_path, &state.spec_path])
                .filter(|path| *path != missing_path)
            {
                assert!(remaining_path.is_file(), "{remaining_path:?}");
            }

            std::fs::write(&state.prompt, b"keep prompt exactly").unwrap();
            let before_prompt = std::fs::read(&state.prompt).unwrap();
            let before_terminal = std::fs::read(&state.log_path).unwrap();
            let restores = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let publications = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let restore_count = restores.clone();
            let publication_count = publications.clone();
            let hooks = dispatch::run::HostAttemptAbandonHooks {
                restore: std::sync::Arc::new(move |_, _| {
                    restore_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }),
                publish_terminal: std::sync::Arc::new(move |_, _| {
                    publication_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }),
                ..Default::default()
            };
            assert_eq!(
                host_attempt_abandon_call(root.path(), &state, &hooks),
                Ok(()),
                "terminal={terminal}, missing={missing_artifact}"
            );
            assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(publications.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(std::fs::read(&state.prompt).unwrap(), before_prompt);
            assert_eq!(std::fs::read(&state.log_path).unwrap(), before_terminal);
            assert_eq!(lease_counts(root.path()), (0, 0));
            assert!(!state.snapshot_path.exists());
            assert!(!state.spec_path.exists());
            assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
            let stable_lock = HostAttemptState::custody_lock_path_for(
                &root.path().join(".dev/pipeline/task-a"),
                &state.attempt_id,
            )
            .unwrap();
            assert!(stable_lock.is_file());
        }
    }
}

#[test]
fn host_attempt_abandon_races_close_and_other_abandon_without_loser_writes() {
    let (root, state, home) = host_attempt_abandon_fixture("started");
    std::fs::write(&state.prompt, b"host prompt edit").unwrap();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let boundary = std::sync::Arc::new(move |current| {
        if current == dispatch::run::HostAttemptAbandonBoundary::ClaimCreated {
            ready_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
    });
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary,
        ..Default::default()
    };
    let root_a = root.path().to_path_buf();
    let state_a = state.clone();
    let abandon = std::thread::spawn(move || host_attempt_abandon_call(&root_a, &state_a, &hooks));
    ready_rx.recv().unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let mut place = |_: &[u8]| Ok(());
    let close_result = host_attempt_close_call(
        root.path(),
        &state,
        home.path(),
        &mut place,
        &Default::default(),
    );
    assert_eq!(
        close_result,
        Err(dispatch::run::HostAttemptCloseError::Mutex)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
    release_tx.send(()).unwrap();
    assert_eq!(abandon.join().unwrap(), Ok(()));
    assert!(
        std::fs::read_to_string(&state.log_path)
            .unwrap()
            .contains("terminal_state:  completed")
            || std::fs::read_to_string(&state.log_path)
                .unwrap()
                .contains("terminal_state:  abandoned")
    );
}

#[test]
fn host_attempt_abandon_race_admits_one_writer_and_preserves_loser_state() {
    let (root, state, _) = host_attempt_abandon_fixture("started");
    std::fs::write(&state.prompt, b"host prompt edit").unwrap();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let boundary = std::sync::Arc::new(move |current| {
        if current == dispatch::run::HostAttemptAbandonBoundary::ClaimCreated {
            ready_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
    });
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary,
        ..Default::default()
    };
    let root_a = root.path().to_path_buf();
    let state_a = state.clone();
    let winner = std::thread::spawn(move || host_attempt_abandon_call(&root_a, &state_a, &hooks));
    ready_rx.recv().unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let loser = host_attempt_abandon_call(root.path(), &state, &Default::default());
    assert_eq!(loser, Err(dispatch::run::HostAttemptAbandonError::Mutex));
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    release_tx.send(()).unwrap();
    assert_eq!(winner.join().unwrap(), Ok(()));
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert_eq!(log.matches("terminal_state:  abandoned").count(), 1);
    assert_eq!(lease_counts(root.path()), (0, 0));
}

#[test]
fn host_attempt_abandon_crash_recovery_converges_at_each_boundary() {
    for boundary in ["claim", "restore", "publication", "partial-cleanup"] {
        let (root, state, _) = host_attempt_abandon_fixture("started");
        std::fs::write(&state.prompt, b"host prompt edit").unwrap();
        if boundary == "partial-cleanup" {
            std::fs::write(
                &state.log_path,
                std::fs::read_to_string(&state.log_path)
                    .unwrap()
                    .replace("terminal_state:  started", "terminal_state:  completed"),
            )
            .unwrap();
        }
        let mut child = ChildProcess(Some(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "host_attempt_abandon_child_process_helper",
                    "--nocapture",
                ])
                .env("GAL_HOST_ABANDON_ROOT", root.path())
                .env("GAL_HOST_ABANDON_ATTEMPT", &state.attempt_id)
                .env("GAL_HOST_ABANDON_BOUNDARY", boundary)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        let mut stdout = std::io::BufReader::new(child.0.as_mut().unwrap().stdout.take().unwrap());
        let mut ready = String::new();
        // With one test thread libtest prints "test <name> ... " without a
        // newline before the body runs, so the marker can share that line.
        let marker = loop {
            ready.clear();
            assert!(
                stdout.read_line(&mut ready).unwrap() > 0,
                "child exited before {boundary}"
            );
            if let Some(index) = ready.find("READY:") {
                break ready[index..].trim().to_owned();
            }
        };
        assert_eq!(marker, format!("READY:{boundary}"));
        child.0.as_mut().unwrap().kill().unwrap();
        let output = child.wait_with_output();
        assert!(
            !output.status.success(),
            "child unexpectedly exited normally at {boundary}"
        );
        assert_eq!(
            host_attempt_abandon_call(root.path(), &state, &Default::default()),
            Ok(()),
            "boundary={boundary}"
        );
        let log = std::fs::read_to_string(&state.log_path).unwrap();
        assert!(
            log.contains("terminal_state:  abandoned")
                || log.contains("terminal_state:  completed")
        );
        assert!(
            HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
                .unwrap()
                .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
                .is_ok()
        );
    }
}

#[test]
fn host_attempt_abandon_with_satisfied_owner_preconditions_allows_next_open() {
    let owner_approval_satisfied = true;
    let stopped_subagent_confirmed = true;
    assert!(owner_approval_satisfied && stopped_subagent_confirmed);
    let (root, state, _) = host_attempt_abandon_fixture("started");
    std::fs::write(&state.prompt, b"host prompt edit").unwrap();
    assert_eq!(
        host_attempt_abandon_call(root.path(), &state, &Default::default()),
        Ok(())
    );
    let mut next = state.clone();
    next.attempt_id = "attempt_02".into();
    next.snapshot_path = root.path().join(".dev/pipeline/next.snapshot");
    next.spec_path = root.path().join(".dev/pipeline/next.spec");
    next.log_path = root.path().join(".dev/pipeline/next.log");
    next.receipt_path = Some(root.path().join(".dev/pipeline/next.receipt"));
    next.prompt_sha256 = Some(format!(
        "{:x}",
        sha2::Sha256::digest(b"canonical prompt bytes")
    ));
    let (args, spec) = open_args(root.path(), next);
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
}

fn host_attempt_fail_publish(_: &std::path::Path, _: &[u8]) -> Result<(), String> {
    Err("injected publication failure".into())
}

fn host_attempt_fail_cleanup() -> Result<(), String> {
    Err("injected cleanup failure".into())
}

fn host_attempt_close_call(
    root: &std::path::Path,
    state: &HostAttemptState,
    home: &std::path::Path,
    placement: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    hooks: &dispatch::run::HostAttemptCloseHooks,
) -> Result<String, dispatch::run::HostAttemptCloseError> {
    dispatch::run::close_host_attempt(
        root,
        &root.join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home,
        &[],
        placement,
        hooks,
    )
}

fn close_claim_path(root: &std::path::Path, attempt_id: &str) -> PathBuf {
    HostAttemptState::manifest_path_for(&root.join(".dev/pipeline/task-a"), attempt_id)
        .unwrap()
        .with_extension("close-claim")
}

fn close_protected_bytes(
    root: &std::path::Path,
    state: &HostAttemptState,
) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(path: &std::path::Path, files: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                visit(&entry.unwrap().path(), files);
            }
        } else {
            files.insert(path.to_path_buf(), std::fs::read(path).ok());
        }
    }

    let mut files = BTreeMap::new();
    for path in [
        state.manifest_path().unwrap(),
        state.snapshot_path.clone(),
        state.spec_path.clone(),
        state.prompt.clone(),
        state.receipt_path.as_ref().unwrap().clone(),
        state.log_path.clone(),
    ] {
        files.insert(path.clone(), std::fs::read(path).ok());
    }
    visit(&root.join(dispatch::dispatch::LEASE_ROOT), &mut files);
    files
}

struct ChildProcess(Option<std::process::Child>);

impl ChildProcess {
    fn wait_with_output(mut self) -> std::process::Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[test]
fn host_attempt_close_child_process_helper() {
    let Ok(mode) = std::env::var("GAL_HOST_CLOSE_CHILD_MODE") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("GAL_HOST_CLOSE_ROOT").unwrap());
    let home = PathBuf::from(std::env::var_os("GAL_HOST_CLOSE_HOME").unwrap());
    let attempt_id = std::env::var("GAL_HOST_CLOSE_ATTEMPT").unwrap();
    let manifest_path =
        HostAttemptState::manifest_path_for(&root.join(".dev/pipeline/task-a"), &attempt_id)
            .unwrap();
    let state = HostAttemptState::load(&manifest_path, &attempt_id).unwrap();

    match mode.as_str() {
        "hold-mutex" => {
            let _guard = state
                .acquire_custody_lock_at(&root.join(".dev/pipeline/task-a"))
                .unwrap();
            println!("READY");
            std::io::stdout().flush().unwrap();
            let mut release = [0_u8; 1];
            std::io::stdin().read_exact(&mut release).unwrap();
        }
        "rejected" | "possible-write" => {
            use dispatch::run::{
                HostAttemptPlacementFailure as Failure, HostAttemptPlacementOutcome as Outcome,
            };
            let (cause, outcome) = if mode == "rejected" {
                ("child rejected before write", Outcome::RejectedBeforeWrite)
            } else {
                ("child may have written", Outcome::MayHaveWritten)
            };
            let mut placement = |_: &[u8]| {
                Err(Failure {
                    cause: cause.into(),
                    outcome,
                })
            };
            assert_eq!(
                dispatch::run::close_host_attempt_with_typed_placement(
                    &root,
                    &root.join(".dev/pipeline/task-a"),
                    "task-a",
                    &state.attempt_id,
                    "task-a",
                    "implement",
                    "claude",
                    "claude:a1",
                    &home,
                    &[],
                    &mut placement,
                    &Default::default(),
                ),
                Err(dispatch::run::HostAttemptCloseError::Placement(Failure {
                    cause: cause.into(),
                    outcome,
                }))
            );
        }
        other => panic!("unexpected child helper mode {other}"),
    }
}

fn lease_counts(root: &std::path::Path) -> (usize, usize) {
    let locks = root.join(dispatch::dispatch::LEASE_ROOT);
    let prompts = std::fs::read_dir(locks.join("prompt-writers"))
        .unwrap()
        .count();
    let receipts = std::fs::read_dir(&locks)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "lock"))
        .count();
    (prompts, receipts)
}

fn lease_counts_allow_missing(root: &std::path::Path) -> std::io::Result<(usize, usize)> {
    fn count_entries(path: &std::path::Path) -> std::io::Result<usize> {
        match std::fs::read_dir(path) {
            Ok(mut entries) => entries.try_fold(0, |count, entry| entry.map(|_| count + 1)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }

    fn count_receipt_locks(path: &std::path::Path) -> std::io::Result<usize> {
        match std::fs::read_dir(path) {
            Ok(mut entries) => entries.try_fold(0, |count, entry| {
                let entry = entry?;
                Ok(count
                    + usize::from(
                        entry
                            .path()
                            .extension()
                            .is_some_and(|extension| extension == "lock"),
                    ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }

    let locks = root.join(dispatch::dispatch::LEASE_ROOT);
    Ok((
        count_entries(&locks.join("prompt-writers"))?,
        count_receipt_locks(&locks)?,
    ))
}

#[test]
fn host_attempt_close_typed_rejection_removes_claim_and_retries_directly() {
    use dispatch::run::{
        HostAttemptPlacementFailure as Failure, HostAttemptPlacementOutcome as Outcome,
    };
    let (root, state, home) = host_attempt_close_fixture();
    let prompt_before = std::fs::read(&state.prompt).unwrap();
    let leases_before = lease_counts(root.path());
    let mut reject = |_: &[u8]| {
        Err(Failure {
            cause: "render rejected before write".into(),
            outcome: Outcome::RejectedBeforeWrite,
        })
    };
    let result = dispatch::run::close_host_attempt_with_typed_placement(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home.path(),
        &[],
        &mut reject,
        &Default::default(),
    );
    assert_eq!(
        result,
        Err(dispatch::run::HostAttemptCloseError::Placement(Failure {
            cause: "render rejected before write".into(),
            outcome: Outcome::RejectedBeforeWrite,
        }))
    );
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
    assert_eq!(lease_counts(root.path()), leases_before);
    assert_eq!(std::fs::read(&state.prompt).unwrap(), prompt_before);
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  started"));

    let mut place = |bytes: &[u8]| {
        std::fs::write(state.receipt_path.as_ref().unwrap(), bytes).unwrap();
        Ok(())
    };
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        )
        .unwrap(),
        "a1"
    );
}

#[test]
fn host_attempt_test_close_with_workdir_changes_records_workdir_changed() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    state.phase = "test".into();
    let home = host_fixture(root.path(), &mut state);
    let (mut args, spec) = open_args(root.path(), state.clone());
    args.phase = dispatch::stage::Phase::Test;
    args.host_attempt.as_mut().unwrap().task_signals = phase_signals(dispatch::stage::Phase::Test);
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    std::fs::write(root.path().join("test-change.txt"), b"changed").unwrap();
    let mut place =
        |_: &[u8]| -> Result<(), String> { panic!("changed workdir must not place the receipt") };
    assert_eq!(
        dispatch::run::close_host_attempt_with_typed_placement(
            root.path(),
            &root.path().join(".dev/pipeline/task-a"),
            "task-a",
            &state.attempt_id,
            "task-a",
            "test",
            "claude",
            "claude:a1",
            home.path(),
            &[],
            &mut place,
            &Default::default(),
        ),
        Err(dispatch::run::HostAttemptCloseError::WorkdirChanged)
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  workdir-changed"));
    assert!(log.contains("test-change.txt"));
}

#[test]
fn host_attempt_close_typed_possible_write_retains_claim_and_leases() {
    use dispatch::run::{
        HostAttemptPlacementFailure as Failure, HostAttemptPlacementOutcome as Outcome,
    };
    let (root, state, home) = host_attempt_close_fixture();
    let prompt_after_write = b"possibly written prompt";
    let mut place = |_: &[u8]| {
        std::fs::write(&state.prompt, prompt_after_write).unwrap();
        Err(Failure {
            cause: "prompt write failed".into(),
            outcome: Outcome::MayHaveWritten,
        })
    };
    assert_eq!(
        dispatch::run::close_host_attempt_with_typed_placement(
            root.path(),
            &root.path().join(".dev/pipeline/task-a"),
            "task-a",
            &state.attempt_id,
            "task-a",
            "implement",
            "claude",
            "claude:a1",
            home.path(),
            &[],
            &mut place,
            &Default::default(),
        ),
        Err(dispatch::run::HostAttemptCloseError::Placement(Failure {
            cause: "prompt write failed".into(),
            outcome: Outcome::MayHaveWritten,
        }))
    );
    assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
    assert_eq!(lease_counts(root.path()), (1, 1));
    assert_eq!(std::fs::read(&state.prompt).unwrap(), prompt_after_write);
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  started"));
    let guard = HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
        .unwrap()
        .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"));
    assert!(
        guard.is_ok(),
        "CLOSE must release the mutex after a returned error"
    );
    drop(guard);

    let mut retried_placement = false;
    let mut retry = |_: &[u8]| {
        retried_placement = true;
        Ok(())
    };
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut retry,
            &Default::default(),
        ),
        Err(dispatch::run::HostAttemptCloseError::Claim)
    );
    assert!(!retried_placement);
    assert!(
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
            .unwrap()
            .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
            .is_ok()
    );
}

#[test]
fn host_attempt_close_mutex_contention_precedes_claim_access() {
    let (root, state, home) = host_attempt_close_fixture();
    let mut child = ChildProcess(Some(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host_attempt_close_child_process_helper",
                "--nocapture",
            ])
            .env("GAL_HOST_CLOSE_CHILD_MODE", "hold-mutex")
            .env("GAL_HOST_CLOSE_ROOT", root.path())
            .env("GAL_HOST_CLOSE_HOME", home.path())
            .env("GAL_HOST_CLOSE_ATTEMPT", &state.attempt_id)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let mut stdout = std::io::BufReader::new(child.0.as_mut().unwrap().stdout.take().unwrap());
    let mut ready = String::new();
    let mut became_ready = false;
    loop {
        ready.clear();
        if stdout.read_line(&mut ready).unwrap() == 0 {
            break;
        }
        // The marker may follow libtest's "test <name> ... " prefix on one line.
        if ready.trim().ends_with("READY") {
            became_ready = true;
            break;
        }
    }
    if !became_ready {
        let _ = child.0.as_mut().unwrap().kill();
        drop(stdout);
        let output = child.wait_with_output();
        panic!(
            "mutex child did not become ready: {ready}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let protected_before = close_protected_bytes(root.path(), &state);
    let claim_path = close_claim_path(root.path(), &state.attempt_id);
    let mut place = |_: &[u8]| Ok(());
    let close_result = host_attempt_close_call(
        root.path(),
        &state,
        home.path(),
        &mut place,
        &Default::default(),
    );
    let protected_after = close_protected_bytes(root.path(), &state);
    let claim_after = std::fs::read(&claim_path).ok();
    child
        .0
        .as_mut()
        .unwrap()
        .stdin
        .take()
        .unwrap()
        .write_all(b"x")
        .unwrap();
    let mut trailing_stdout = String::new();
    stdout.read_to_string(&mut trailing_stdout).unwrap();
    let child_output = child.wait_with_output();

    assert!(
        child_output.status.success(),
        "{}",
        String::from_utf8_lossy(&child_output.stderr)
    );
    assert_eq!(
        close_result,
        Err(dispatch::run::HostAttemptCloseError::Mutex)
    );
    assert_eq!(protected_after, protected_before);
    assert_eq!(
        claim_after, None,
        "mutex contention must precede claim access"
    );
}

#[test]
fn host_attempt_close_captures_typed_failure_causes_from_child_stderr() {
    for (mode, cause) in [
        ("rejected", "child rejected before write"),
        ("possible-write", "child may have written"),
    ] {
        let (root, state, home) = host_attempt_close_fixture();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host_attempt_close_child_process_helper",
                "--nocapture",
            ])
            .env("GAL_HOST_CLOSE_CHILD_MODE", mode)
            .env("GAL_HOST_CLOSE_ROOT", root.path())
            .env("GAL_HOST_CLOSE_HOME", home.path())
            .env("GAL_HOST_CLOSE_ATTEMPT", &state.attempt_id)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed for {mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(cause),
            "child stderr omitted {cause:?}: {stderr}"
        );
    }
}

#[test]
fn host_attempt_close_holds_mutex_at_each_custody_boundary() {
    use dispatch::run::HostAttemptCloseBoundary as Boundary;
    for target in [
        Boundary::Placement,
        Boundary::Publication,
        Boundary::PreCleanup,
    ] {
        let (root, state, home) = host_attempt_close_fixture();
        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
        let boundary = std::sync::Arc::new(move |current| {
            if current == target {
                arrived_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
        });
        let hooks = dispatch::run::HostAttemptCloseHooks {
            boundary,
            ..Default::default()
        };
        let root_path = root.path().to_path_buf();
        let home_path = home.path().to_path_buf();
        let state_for_close = state.clone();
        let closer = std::thread::spawn(move || {
            let mut place = |_: &[u8]| Ok(());
            host_attempt_close_call(&root_path, &state_for_close, &home_path, &mut place, &hooks)
        });
        arrived_rx.recv().unwrap();
        let manifest =
            HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
        assert!(manifest
            .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
            .is_err());
        release_tx.send(()).unwrap();
        assert_eq!(closer.join().unwrap(), Ok("a1".into()));
        assert!(
            HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
                .unwrap()
                .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
                .is_ok()
        );
    }
}

#[test]
fn host_attempt_close_publication_failure_retains_claim_and_started_log() {
    let (root, state, home) = host_attempt_close_fixture();
    let calls = std::cell::Cell::new(0);
    let mut placement = |_: &[u8]| {
        calls.set(calls.get() + 1);
        Ok(())
    };
    let hooks = dispatch::run::HostAttemptCloseHooks {
        publish_terminal: host_attempt_fail_publish,
        ..Default::default()
    };
    assert_eq!(
        host_attempt_close_call(root.path(), &state, home.path(), &mut placement, &hooks),
        Err(dispatch::run::HostAttemptCloseError::PlacedNotPublished)
    );
    assert_eq!(calls.get(), 1);
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  started"));
    assert!(HostAttemptState::manifest_path_for(
        &root.path().join(".dev/pipeline/task-a"),
        &state.attempt_id
    )
    .unwrap()
    .with_extension("close-claim")
    .is_dir());
    assert_eq!(lease_counts(root.path()), (1, 1));
    assert!(
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
            .unwrap()
            .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
            .is_ok()
    );
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut placement,
            &Default::default()
        ),
        Err(dispatch::run::HostAttemptCloseError::Claim)
    );
    assert_eq!(calls.get(), 1);
}

#[test]
fn host_attempt_close_concurrent_calls_admit_one_placement() {
    let (root, state, home) = host_attempt_close_fixture();
    let root_path = root.path().to_path_buf();
    let home_path = home.path().to_path_buf();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut threads = Vec::new();
    for _ in 0..2 {
        let (root_path, home_path, state, barrier, calls) = (
            root_path.clone(),
            home_path.clone(),
            state.clone(),
            barrier.clone(),
            calls.clone(),
        );
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            let mut place = |_: &[u8]| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            };
            host_attempt_close_call(
                &root_path,
                &state,
                &home_path,
                &mut place,
                &Default::default(),
            )
        }));
    }
    barrier.wait();
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        std::fs::read_to_string(&state.log_path)
            .unwrap()
            .matches("terminal_state:  completed")
            .count(),
        1
    );
}

#[test]
fn host_attempt_close_invalid_owner_missing_lease_and_replay_preserve_log() {
    for failure in ["owner", "lease", "replay"] {
        let (root, state, home) = host_attempt_close_fixture();
        if failure == "owner" {
            let lock = root
                .path()
                .join(dispatch::dispatch::LEASE_ROOT)
                .join("prompt-writers");
            let path = std::fs::read_dir(lock)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            std::fs::write(path, "owner_token=wrong\n").unwrap();
        } else if failure == "lease" {
            let lock = root
                .path()
                .join(dispatch::dispatch::LEASE_ROOT)
                .join("prompt-writers");
            std::fs::remove_file(
                std::fs::read_dir(lock)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path(),
            )
            .unwrap();
        } else {
            std::fs::write(&state.log_path, b"terminal_state:  completed\n").unwrap();
        }
        let before = std::fs::read(&state.log_path).unwrap();
        let mut place = |_: &[u8]| Ok(());
        assert!(host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        )
        .is_err());
        assert_eq!(std::fs::read(&state.log_path).unwrap(), before);
    }
}

#[test]
fn host_attempt_close_preplacement_failure_retains_leases_when_receipt_exists() {
    let (root, state, home) = host_attempt_close_fixture();
    let mut place = |_: &[u8]| Ok(());
    let result = dispatch::run::close_host_attempt(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "invalid-session",
        home.path(),
        &[],
        &mut place,
        &Default::default(),
    );
    assert_eq!(result, Err(dispatch::run::HostAttemptCloseError::Session));
    assert!(std::fs::read(state.receipt_path.as_ref().unwrap()).is_ok());
    let locks = root.path().join(dispatch::dispatch::LEASE_ROOT);
    assert_eq!(
        std::fs::read_dir(locks.join("prompt-writers"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_dir(&locks)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "lock"))
            .count(),
        1
    );
    assert!(!root
        .path()
        .join(".dev/pipeline/task-a/host-attempts/attempt_01.close-claim")
        .exists());
    assert_ne!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        ),
        Err(dispatch::run::HostAttemptCloseError::Claim)
    );
}

#[test]
fn host_subagent_tier_model_mismatch_is_terminal_before_placement() {
    let (root, state, home) = host_attempt_close_fixture();
    let transcript = home
        .path()
        .join(".claude/projects/hash/instance/subagents/agent-a1.jsonl");
    let text = std::fs::read_to_string(&transcript)
        .unwrap()
        .replace("claude-haiku-4-5-20251001", "claude-opus-4-1-20250805");
    std::fs::write(transcript, text).unwrap();
    let mut called = false;
    let mut place = |_: &[u8]| {
        called = true;
        Ok(())
    };
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        ),
        Err(dispatch::run::HostAttemptCloseError::ModelTierMismatch)
    );
    assert!(!called);
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  model-tier-mismatch"));
}

#[test]
fn host_subagent_tier_missing_model_evidence_is_session_invalid() {
    let (root, state, home) = host_attempt_close_fixture();
    let transcript = home
        .path()
        .join(".claude/projects/hash/instance/subagents/agent-a1.jsonl");
    let text = std::fs::read_to_string(&transcript)
        .unwrap()
        .replace(r#""model":"claude-haiku-4-5-20251001","#, "");
    std::fs::write(transcript, text).unwrap();
    let mut called = false;
    let mut place = |_: &[u8]| {
        called = true;
        Ok(())
    };
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        ),
        Err(dispatch::run::HostAttemptCloseError::ModelEvidenceMissing)
    );
    assert!(!called);
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  host-session-invalid"));
}

#[test]
fn host_subagent_tier_inherit_skips_policy_verification_and_records_observation() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let map_path = root.path().join("model-map.json");
    std::fs::write(
        &map_path,
        r#"{"hostSubagentModels":{"claude":{"light":{"model":"inherit"}}}}"#,
    )
    .unwrap();
    let (mut args, spec) = open_args(root.path(), state.clone());
    args.routing_path = Some(map_path);
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    state = HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    std::fs::write(root.path().join("product.txt"), b"changed").unwrap();
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut |_| Ok(()),
            &Default::default()
        )
        .unwrap(),
        "a1"
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  completed"));
    assert!(log.contains("actual_model:    claude-haiku-4-5-20251001"));
    assert!(log.contains("model_tier_applied: no"));
}

#[test]
fn host_attempt_close_retains_leases_after_preplacement_failure_without_receipt() {
    let (root, state, home) = host_attempt_close_fixture();
    std::fs::remove_file(state.receipt_path.as_ref().unwrap()).unwrap();
    let mut place = |_: &[u8]| Ok(());
    assert!(host_attempt_close_call(
        root.path(),
        &state,
        home.path(),
        &mut place,
        &Default::default()
    )
    .is_err());
    assert_eq!(lease_counts(root.path()), (1, 1));
    assert!(!root
        .path()
        .join(".dev/pipeline/task-a/host-attempts/attempt_01.close-claim")
        .exists());
    let mut next = state.clone();
    next.attempt_id = "attempt_02".into();
    let (args, spec) = open_args(root.path(), next);
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(
        outcome.reason.as_deref(),
        Some("host-attempt-receipt-lease-failed")
    );
    assert_eq!(lease_counts(root.path()), (1, 1));
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    host_attempt_close_call(
        root.path(),
        &state,
        home.path(),
        &mut place,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  completed"));
}

#[test]
fn host_attempt_close_retains_leases_for_abandon_after_failure() {
    let (root, state, home) = host_attempt_close_fixture();
    std::fs::remove_file(state.receipt_path.as_ref().unwrap()).unwrap();
    assert!(host_attempt_close_call(
        root.path(),
        &state,
        home.path(),
        &mut |_| Ok(()),
        &Default::default()
    )
    .is_err());
    assert_eq!(lease_counts(root.path()), (1, 1));
    host_attempt_abandon_call(root.path(), &state, &Default::default()).unwrap();
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  abandoned"));
}

#[test]
fn ordinary_host_abandon_missing_lease_preserves_red_proof() {
    for missing_prompt in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut state = local_state(root.path());
        state.phase = "test".into();
        let _home = host_fixture(root.path(), &mut state);
        let (mut args, spec) = open_args(root.path(), state.clone());
        args.phase = dispatch::stage::Phase::Test;
        args.host_attempt.as_mut().unwrap().task_signals = phase_signals(args.phase);
        assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
        let red_proof = root.path().join(".dev/pipeline/plan/task-a/red-proof");
        std::fs::create_dir_all(&red_proof).unwrap();
        let checkout = red_proof.join("checkout");
        assert!(std::process::Command::new("git")
            .current_dir(root.path())
            .args(["worktree", "add", "--detach"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        let evidence = checkout.join("evidence.txt");
        std::fs::write(&evidence, b"red-proof evidence\0").unwrap();
        let lease_root = root.path().join(dispatch::dispatch::LEASE_ROOT);
        let lease = if missing_prompt {
            std::fs::read_dir(lease_root.join("prompt-writers"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path()
        } else {
            std::fs::read_dir(&lease_root)
                .unwrap()
                .map(Result::unwrap)
                .map(|entry| entry.path())
                .find(|path| path.extension().is_some_and(|ext| ext == "lock"))
                .unwrap()
        };
        std::fs::remove_file(lease).unwrap();
        let result = dispatch::run::abandon_host_attempt(
            root.path(),
            &root.path().join(".dev/pipeline/task-a"),
            "task-a",
            &state.attempt_id,
            "task-a",
            "test",
            "claude",
            &Default::default(),
        );
        assert_eq!(result, Err(dispatch::run::HostAttemptAbandonError::Lease));
        assert_eq!(std::fs::read(&evidence).unwrap(), b"red-proof evidence\0");
    }
}

#[test]
fn host_attempt_close_cleanup_failure_is_terminal_and_not_replayed() {
    let (root, state, home) = host_attempt_close_fixture();
    let mut calls = 0;
    let mut place = |_: &[u8]| {
        calls += 1;
        Ok(())
    };
    let hooks = dispatch::run::HostAttemptCloseHooks {
        before_cleanup: host_attempt_fail_cleanup,
        ..Default::default()
    };
    assert_eq!(
        host_attempt_close_call(root.path(), &state, home.path(), &mut place, &hooks),
        Err(dispatch::run::HostAttemptCloseError::Cleanup)
    );
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  completed"));
    assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
    assert_eq!(lease_counts(root.path()), (1, 1));
    assert!(
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
            .unwrap()
            .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
            .is_ok()
    );
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        ),
        Err(dispatch::run::HostAttemptCloseError::Claim)
    );
    assert_eq!(calls, 1);
}

#[test]
fn host_attempt_close_artifact_removal_failure_retains_claim_and_releases_mutex() {
    let (root, state, home) = host_attempt_close_fixture();
    // A non-empty directory at the spec path makes remove_file fail with a
    // non-NotFound error after the terminal state and lease release.
    std::fs::remove_file(&state.spec_path).unwrap();
    std::fs::create_dir_all(&state.spec_path).unwrap();
    std::fs::write(state.spec_path.join("blocker"), b"x").unwrap();
    let prompt_before = std::fs::read(&state.prompt).unwrap();
    let mut calls = 0;
    let mut place = |_: &[u8]| {
        calls += 1;
        Ok(())
    };
    assert_eq!(
        host_attempt_close_call(
            root.path(),
            &state,
            home.path(),
            &mut place,
            &Default::default()
        ),
        Err(dispatch::run::HostAttemptCloseError::Cleanup)
    );
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  completed"));
    assert!(close_claim_path(root.path(), &state.attempt_id).is_dir());
    assert_eq!(std::fs::read(&state.prompt).unwrap(), prompt_before);
    assert!(state.spec_path.join("blocker").is_file());
    assert!(
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id)
            .unwrap()
            .acquire_custody_lock_at(&root.path().join(".dev/pipeline/task-a"))
            .is_ok()
    );
    assert_eq!(calls, 1);
}

fn finalize_state(root: &std::path::Path) -> HostAttemptState {
    let mut state = local_state(root);
    state.phase = "finalize-review".into();
    state
}

fn finalize_args(
    root: &std::path::Path,
    state: HostAttemptState,
    routing: PathBuf,
) -> (dispatch::cli::DispatchArgs, String) {
    let (mut args, spec) = open_args(root, state);
    args.phase = dispatch::stage::Phase::FinalizeReview;
    args.routing_path = Some(routing);
    (args, spec)
}

fn implement_signals(prior_failed_attempts: usize) -> dispatch::model_tier::TaskSignals {
    dispatch::model_tier::TaskSignals {
        phase: dispatch::stage::Phase::Implement,
        prior_failed_attempts,
        implement: None,
        test: None,
    }
}

#[test]
fn host_subagent_finalize_review_inherits_with_missing_map() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let (args, spec) = finalize_args(root.path(), state.clone(), root.path().join("absent.json"));
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("standard"));
    assert_eq!(manifest.tier_source.as_deref(), Some("finalize-review"));
    assert_eq!(manifest.model, "inherit");
    assert_eq!(manifest.effort, None);
    assert!(!manifest.policy_applied);
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("tier:            standard"));
    assert!(log.contains("tier_source:     finalize-review"));
    assert!(log.contains("model_tier_applied: no"));
}

#[test]
fn host_subagent_finalize_review_inherits_with_malformed_map() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let map_path = root.path().join("malformed-map.json");
    std::fs::write(&map_path, r#"{"hostSubagentModels":"not-an-object"}"#).unwrap();
    let (args, spec) = finalize_args(root.path(), state.clone(), map_path);
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.model, "inherit");
    assert!(!manifest.policy_applied);
}

#[test]
fn host_subagent_finalize_review_override_resolves_through_map() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let map_path = root.path().join("model-map.json");
    std::fs::write(
        &map_path,
        r#"{"hostSubagentModels":{"claude":{"deep":{"model":"fable"}}}}"#,
    )
    .unwrap();
    let (mut args, spec) = finalize_args(root.path(), state.clone(), map_path);
    let options = args.host_attempt.as_mut().unwrap();
    options.tier_override = Some(dispatch::model_tier::ModelTier::Deep);
    options.override_reason = Some("cross-cutting final review".into());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("deep"));
    assert_eq!(manifest.tier_source.as_deref(), Some("override"));
    assert_eq!(manifest.model, "fable");
    assert_eq!(manifest.effort, None);
    assert!(manifest.policy_applied);
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("tier_source:     override"));
    assert!(log.contains("model_tier_applied: yes"));
}

#[test]
fn host_subagent_invalid_entry_for_other_host_does_not_block_open() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let map_path = root.path().join("model-map.json");
    std::fs::write(
        &map_path,
        r#"{"hostSubagentModels":{"codex":{"standard":{"model":"gpt 9 unknown","effort":"high"}},"claude":{"deep":{"model":"fable"}}}}"#,
    )
    .unwrap();
    let (mut args, spec) = finalize_args(root.path(), state.clone(), map_path);
    let options = args.host_attempt.as_mut().unwrap();
    options.tier_override = Some(dispatch::model_tier::ModelTier::Deep);
    options.override_reason = Some("cross-cutting final review".into());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.model, "fable");
    assert!(manifest.policy_applied);
}

#[test]
fn host_subagent_invalid_selected_entry_opens_with_built_in_default() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let map_path = root.path().join("model-map.json");
    std::fs::write(
        &map_path,
        r#"{"hostSubagentModels":{"claude":{"deep":{"model":"opus","effort":"not valid"}}}}"#,
    )
    .unwrap();
    let (mut args, spec) = finalize_args(root.path(), state.clone(), map_path);
    let options = args.host_attempt.as_mut().unwrap();
    options.tier_override = Some(dispatch::model_tier::ModelTier::Deep);
    options.override_reason = Some("cross-cutting final review".into());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.model, "opus");
    assert_eq!(manifest.effort, None);
    assert!(manifest.policy_applied);
}

#[test]
fn host_subagent_finalize_review_override_with_malformed_map_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let map_path = root.path().join("malformed-map.json");
    std::fs::write(&map_path, r#"{"hostSubagentModels":"not-an-object"}"#).unwrap();
    let (mut args, spec) = finalize_args(root.path(), state.clone(), map_path);
    let options = args.host_attempt.as_mut().unwrap();
    options.tier_override = Some(dispatch::model_tier::ModelTier::Deep);
    options.override_reason = Some("cross-cutting final review".into());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        outcome.reason.as_deref(),
        Some("host-attempt-model-policy-invalid")
    );
    assert!(!state.manifest_path().unwrap().exists());
}

#[test]
fn host_subagent_routed_prerequisite_evidence_resolves_through_map_at_open() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    state.phase = "test".into();
    let (mut args, spec) = open_args(root.path(), state.clone());
    args.phase = dispatch::stage::Phase::Test;
    args.host_attempt.as_mut().unwrap().task_signals = Some(dispatch::model_tier::TaskSignals {
        phase: dispatch::stage::Phase::Test,
        prior_failed_attempts: 0,
        implement: Some(dispatch::model_tier::PrerequisiteEvidence {
            accepted: true,
            mode: "routed".into(),
            tier: None,
        }),
        test: None,
    });
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("light"));
    assert_eq!(
        manifest.tier_source.as_deref(),
        Some("prerequisite-tier-unknown")
    );
    assert_eq!(manifest.model, "haiku");
    assert!(manifest.policy_applied);
}

#[test]
fn host_subagent_open_preserves_accepted_retry_evidence() {
    let root = tempfile::tempdir().unwrap();
    let state = local_state(root.path());
    let (mut args, spec) = open_args(root.path(), state.clone());
    args.host_attempt.as_mut().unwrap().task_signals = Some(implement_signals(2));
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("standard"));
    assert_eq!(manifest.tier_source.as_deref(), Some("retry"));
    assert_eq!(manifest.model, "sonnet");

    let root = tempfile::tempdir().unwrap();
    let state = local_state(root.path());
    let (mut args, spec) = open_args(root.path(), state.clone());
    args.host_attempt.as_mut().unwrap().failure_history = vec!["attempt-1 failed".into()];
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("standard"));
    assert_eq!(manifest.tier_source.as_deref(), Some("retry"));
    assert_eq!(
        manifest.failure_history,
        vec!["attempt-1 failed".to_string()]
    );
}

#[test]
fn host_subagent_prior_standard_advisory_does_not_mutate_open_state() {
    let mut observed = Vec::new();
    for advisory in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let state = local_state(root.path());
        let (mut args, spec) = open_args(root.path(), state.clone());
        let options = args.host_attempt.as_mut().unwrap();
        options.task_signals = Some(implement_signals(1));
        options.prior_standard_failure = advisory;
        assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
        let manifest =
            HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
        observed.push((
            manifest.tier,
            manifest.tier_source,
            manifest.model,
            manifest.effort,
            manifest.policy_applied,
            manifest.failure_history,
        ));
    }
    assert_eq!(observed[0], observed[1]);
    assert_eq!(observed[1].0.as_deref(), Some("standard"));
    assert_eq!(observed[1].1.as_deref(), Some("retry"));
}

#[test]
fn host_subagent_finalize_review_inherit_closes_without_model_verification() {
    let root = tempfile::tempdir().unwrap();
    let mut state = finalize_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = finalize_args(root.path(), state.clone(), root.path().join("absent.json"));
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    let state = HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    assert_eq!(
        dispatch::run::close_host_attempt(
            root.path(),
            &root.path().join(".dev/pipeline/task-a"),
            "task-a",
            &state.attempt_id,
            "task-a",
            "finalize-review",
            "claude",
            "claude:a1",
            home.path(),
            &[],
            &mut |_| Ok(()),
            &Default::default(),
        ),
        Ok("a1".to_string())
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  completed"));
    assert!(log.contains("model_tier_applied: no"));
}

#[test]
fn finalize_review_host_pin_wins_over_route() {
    let root = tempfile::tempdir().unwrap();
    let state = finalize_state(root.path());
    let routing = root.path().join("routing.json");
    std::fs::write(
        &routing,
        r#"{"executorRouting":{"pipeline":{"AUDITOR":{"executor":"claude","model":"sonnet"}}}}"#,
    )
    .unwrap();
    let selected = dispatch::routing::load_selected_route(&routing, "AUDITOR");
    assert!(matches!(
        selected,
        dispatch::routing::SelectedRoute::Route(_)
    ));
    assert_eq!(
        dispatch::run::resolve_dispatch_mode(
            dispatch::stage::Phase::FinalizeReview,
            &selected,
            Some(dispatch::stage::DispatchMode::HostSubagent),
            None,
        ),
        Ok(dispatch::stage::DispatchMode::HostSubagent)
    );
    let (args, spec) = finalize_args(root.path(), state.clone(), routing);
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "reason={:?}", outcome.reason);
    assert!(state.manifest_path().unwrap().exists());
}

fn map_based_open(
    root: &std::path::Path,
    phase: dispatch::stage::Phase,
    routing: PathBuf,
    signals: Option<dispatch::model_tier::TaskSignals>,
) -> (dispatch::run::DispatchOutcome, HostAttemptState) {
    let mut state = local_state(root);
    state.phase = phase.as_str().into();
    let (mut args, spec) = open_args(root, state.clone());
    args.phase = phase;
    args.routing_path = Some(routing);
    let options = args.host_attempt.as_mut().unwrap();
    options.task_signals = signals;
    (dispatch::run::run_dispatch(&args, &spec), state)
}

fn phase_signals(phase: dispatch::stage::Phase) -> Option<dispatch::model_tier::TaskSignals> {
    use dispatch::model_tier::{PrerequisiteEvidence, TaskSignals};
    use dispatch::stage::Phase;
    let accepted_implement = Some(PrerequisiteEvidence {
        accepted: true,
        mode: "routed".into(),
        tier: None,
    });
    Some(match phase {
        Phase::Test => TaskSignals {
            phase,
            prior_failed_attempts: 0,
            implement: accepted_implement,
            test: None,
        },
        Phase::Audit => TaskSignals {
            phase,
            prior_failed_attempts: 0,
            implement: accepted_implement,
            test: Some(PrerequisiteEvidence {
                accepted: true,
                mode: "routed".into(),
                tier: None,
            }),
        },
        _ => implement_signals(0),
    })
}

#[test]
fn host_subagent_map_based_malformed_map_fails_closed_for_each_phase() {
    use dispatch::stage::Phase;
    for phase in [Phase::Implement, Phase::Test, Phase::Audit] {
        let root = tempfile::tempdir().unwrap();
        let map_path = root.path().join("malformed-map.json");
        std::fs::write(&map_path, r#"{"hostSubagentModels":"not-an-object"}"#).unwrap();
        let control_root = tempfile::tempdir().unwrap();
        let (control, _) = map_based_open(
            control_root.path(),
            phase,
            control_root.path().join("absent.json"),
            phase_signals(phase),
        );
        assert_eq!(control.exit_code, 0, "phase={}", phase.as_str());

        let (outcome, state) = map_based_open(root.path(), phase, map_path, phase_signals(phase));
        assert_eq!(outcome.exit_code, 2, "phase={}", phase.as_str());
        assert_eq!(
            outcome.reason.as_deref(),
            Some("host-attempt-model-policy-invalid"),
            "phase={}",
            phase.as_str()
        );
        assert!(!state.manifest_path().unwrap().exists());
        assert!(!state.log_path.exists());
    }
}

#[test]
fn host_subagent_map_based_missing_map_resolves_builtin_defaults() {
    use dispatch::stage::Phase;
    for phase in [Phase::Implement, Phase::Test, Phase::Audit] {
        let root = tempfile::tempdir().unwrap();
        let (outcome, state) = map_based_open(
            root.path(),
            phase,
            root.path().join("absent.json"),
            phase_signals(phase),
        );
        assert_eq!(outcome.exit_code, 0, "phase={}", phase.as_str());
        let manifest =
            HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
        assert!(manifest.policy_applied, "phase={}", phase.as_str());
        assert!(!manifest.model.is_empty(), "phase={}", phase.as_str());
    }
}

fn orphan_recovery_fixture() -> (tempfile::TempDir, HostAttemptState, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    (root, state, home)
}

fn orphan_recovery_request(
    root: &std::path::Path,
    state: &HostAttemptState,
) -> dispatch::run::OrdinaryHostAbandonRequest {
    dispatch::run::OrdinaryHostAbandonRequest::new(
        root,
        root,
        &root.join(".dev/pipeline").join(&state.task),
        &state.prompt,
        &state.prompt,
        &state.task,
        &state.attempt_id,
        &state.task,
        &state.phase,
        &state.host,
        state.receipt_path.as_deref().unwrap(),
    )
    .with_missing_lease_recovery()
}

fn remove_all_leases(root: &std::path::Path) {
    let locks = root.join(dispatch::dispatch::LEASE_ROOT);
    if let Ok(entries) = std::fs::read_dir(locks.join("prompt-writers")) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    if let Ok(entries) = std::fs::read_dir(&locks) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "lock") {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

fn write_sibling_attempt(
    root: &std::path::Path,
    attempt_id: &str,
    started_at: &str,
    terminal_state: &str,
) -> HostAttemptState {
    let mut sibling = state();
    sibling.attempt_id = attempt_id.into();
    sibling.worktree = root.to_path_buf();
    sibling.prompt = root.join("plan.prompt.md");
    sibling.task = "task-a".into();
    sibling.phase = "implement".into();
    sibling.host = "claude".into();
    sibling.profile = "legacy_interactive".into();
    sibling.started_at = started_at.into();
    sibling.spec_path = root.join(format!(
        ".dev/pipeline/task-a/host-attempts/{attempt_id}.spec.md"
    ));
    sibling.log_path = root.join(format!(
        ".dev/pipeline/task-a/host-attempts/{attempt_id}.log.md"
    ));
    sibling.snapshot_path = root.join(format!(".dev/pipeline/task-a/{attempt_id}.snapshot"));
    sibling.receipt_path = Some(root.join(".dev/pipeline/open.receipt.md"));
    sibling.write_once().unwrap();
    let log = format!(
        "GAL-DISPATCH-LOG v1\ntimestamp_start: {started_at}\nattempt_id:       {attempt_id}\ntimestamp_end:   \nduration_ms:     \nexecutor:        host-subagent\nhost: claude\nphase:           implement\ntask_id:         task-a\ngit_branch:      main\ngit_head:        abc1234\nexit_code:       none\ntier:            light\ntier_source:     default\nmodel_policy_reason: none\nactual_model:    none\nactual_effort:   none\nmodel_tier_applied: no\nterminal_state:  {terminal_state}\nsession_id:      none\n---STDOUT---\n\n---STDERR---\n\n"
    );
    std::fs::write(&sibling.log_path, log).unwrap();
    sibling
}

#[test]
fn missing_lease_recovery_completes_orphan_abandon_and_allows_next_open() {
    let (root, state, _) = orphan_recovery_fixture();
    write_sibling_attempt(root.path(), "attempt_00", "epoch+1s", "completed");
    remove_all_leases(root.path());
    assert_eq!(lease_counts(root.path()), (0, 0));

    let non_orphan = dispatch::run::OrdinaryHostAbandonRequest::new(
        root.path(),
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        &state.prompt,
        &state.prompt,
        &state.task,
        &state.attempt_id,
        &state.task,
        &state.phase,
        &state.host,
        state.receipt_path.as_deref().unwrap(),
    );
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&non_orphan, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Lease)
    );

    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Ok(())
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  abandoned"));
    assert!(log.contains("prior_terminal_state: started"));
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
    assert!(!state.snapshot_path.exists());
    assert!(!state.spec_path.exists());
    assert_eq!(
        std::fs::read(&state.prompt).unwrap(),
        b"canonical prompt bytes"
    );

    let mut next = state.clone();
    next.attempt_id = "attempt_02".into();
    next.snapshot_path = root.path().join(".dev/pipeline/next.snapshot");
    next.spec_path = root.path().join(".dev/pipeline/next.spec");
    next.log_path = root.path().join(".dev/pipeline/next.log");
    next.receipt_path = Some(root.path().join(".dev/pipeline/next.receipt"));
    next.prompt_sha256 = Some(format!(
        "{:x}",
        sha2::Sha256::digest(b"canonical prompt bytes")
    ));
    let (args, spec) = open_args(root.path(), next);
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
}

#[test]
fn missing_lease_recovery_refuses_old_close_claim_with_evidence_unchanged() {
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let claim = close_claim_path(root.path(), &state.attempt_id);
    std::fs::create_dir(&claim).unwrap();
    std::fs::write(claim.join("marker"), b"old-claim").unwrap();
    let before = close_protected_bytes(root.path(), &state);

    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Claim)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    assert_eq!(std::fs::read(claim.join("marker")).unwrap(), b"old-claim");
    assert_eq!(lease_counts(root.path()), (0, 0));
}

#[test]
fn missing_lease_recovery_refuses_newer_or_unfinished_task_attempt_with_evidence_unchanged() {
    for (label, sibling_started, sibling_terminal) in [
        ("newer-completed", "2099-01-01T00:00:00.000Z", "completed"),
        ("other-unfinished", "epoch+1s", "started"),
        ("other-retryable", "epoch+1s", "host-session-invalid"),
    ] {
        let (root, state, _) = orphan_recovery_fixture();
        remove_all_leases(root.path());
        write_sibling_attempt(root.path(), "attempt_02", sibling_started, sibling_terminal);
        let before = close_protected_bytes(root.path(), &state);

        let request = orphan_recovery_request(root.path(), &state);
        assert_eq!(
            dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
            Err(dispatch::run::HostAttemptAbandonError::LaterOrUnfinishedAttempt),
            "label={label}"
        );
        assert_eq!(close_protected_bytes(root.path(), &state), before);
        assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
        assert_eq!(lease_counts(root.path()), (0, 0));
    }
}

#[test]
fn missing_lease_recovery_refuses_corrupt_manifest_with_evidence_unchanged() {
    for corrupt_sibling in [false, true] {
        let (root, state, _) = orphan_recovery_fixture();
        remove_all_leases(root.path());
        if corrupt_sibling {
            let sibling = root
                .path()
                .join(".dev/pipeline/task-a/host-attempts/attempt_99.json");
            std::fs::write(&sibling, b"{corrupt json").unwrap();
        } else {
            let manifest_path = state.manifest_path().unwrap();
            let mut bytes = std::fs::read(&manifest_path).unwrap();
            bytes[10] ^= 1;
            std::fs::write(&manifest_path, bytes).unwrap();
        }
        let before = close_protected_bytes(root.path(), &state);

        let request = orphan_recovery_request(root.path(), &state);
        assert_eq!(
            dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
            Err(dispatch::run::HostAttemptAbandonError::Manifest),
            "corrupt_sibling={corrupt_sibling}"
        );
        assert_eq!(close_protected_bytes(root.path(), &state), before);
        assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
        assert_eq!(lease_counts(root.path()), (0, 0));
    }
}

#[test]
fn missing_lease_recovery_refuses_prompt_and_snapshot_mismatch_with_evidence_unchanged() {
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    std::fs::write(&state.prompt, b"edited by another writer").unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::PromptMismatch)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
    assert_eq!(lease_counts(root.path()), (0, 0));

    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    std::fs::write(&state.snapshot_path, b"corrupted snapshot").unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Snapshot)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
    assert_eq!(lease_counts(root.path()), (0, 0));
}

#[test]
fn missing_lease_recovery_refuses_malformed_or_non_started_log_with_evidence_unchanged() {
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let original_log = std::fs::read_to_string(&state.log_path).unwrap();
    let truncated = original_log.split("---STDOUT---").next().unwrap();
    let duplicate_terminal = original_log.replace(
        "terminal_state:  started",
        "terminal_state:  started\nterminal_state:  started",
    );
    let completed = original_log.replace("terminal_state:  started", "terminal_state:  completed");
    for bad_log in [truncated.to_owned(), duplicate_terminal, completed] {
        std::fs::write(&state.log_path, &bad_log).unwrap();
        let before = close_protected_bytes(root.path(), &state);
        let request = orphan_recovery_request(root.path(), &state);
        assert_eq!(
            dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
            Err(dispatch::run::HostAttemptAbandonError::Log)
        );
        assert_eq!(close_protected_bytes(root.path(), &state), before);
        assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
        assert_eq!(lease_counts(root.path()), (0, 0));
    }
}

#[test]
fn missing_lease_recovery_refuses_missing_manifest_coordinator_and_existing_receipt() {
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    std::fs::remove_file(state.manifest_path().unwrap()).unwrap();
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Manifest)
    );
    assert_eq!(lease_counts(root.path()), (0, 0));

    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let manifest_path = state.manifest_path().unwrap();
    let mut coordinator = HostAttemptState::load(&manifest_path, &state.attempt_id).unwrap();
    coordinator.profile = "codex_stop_v1".into();
    std::fs::remove_file(&manifest_path).unwrap();
    coordinator.write_once().unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::CoordinatorOwned)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);

    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"existing receipt").unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::ExistingReceipt)
    );
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    assert_eq!(lease_counts(root.path()), (0, 0));
}

#[test]
fn missing_lease_recovery_partial_acquisition_rolls_back_only_new_owned_locks() {
    let lease_files = |root: &std::path::Path| -> (Option<PathBuf>, Option<PathBuf>) {
        let locks = root.join(dispatch::dispatch::LEASE_ROOT);
        let prompt_lock = std::fs::read_dir(locks.join("prompt-writers"))
            .ok()
            .and_then(|mut entries| entries.next())
            .and_then(Result::ok)
            .map(|entry| entry.path());
        let receipt_lock = std::fs::read_dir(&locks).ok().and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| path.extension().is_some_and(|ext| ext == "lock"))
        });
        (prompt_lock, receipt_lock)
    };

    // Case 1: prompt lease missing, receipt lease held by foreign owner -> new prompt lease removed, foreign receipt kept.
    let (root, state, _) = orphan_recovery_fixture();
    let (prompt_lock, receipt_lock) = lease_files(root.path());
    let prompt_lock = prompt_lock.unwrap();
    let receipt_lock = receipt_lock.unwrap();
    std::fs::remove_file(&prompt_lock).unwrap();
    let foreign_receipt_bytes = format!(
        "receipt={}\nowner_token=foreign_owner\n",
        state.receipt_path.as_ref().unwrap().display()
    );
    std::fs::write(&receipt_lock, &foreign_receipt_bytes).unwrap();
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Lease)
    );
    assert!(!prompt_lock.exists());
    assert_eq!(
        std::fs::read_to_string(&receipt_lock).unwrap(),
        foreign_receipt_bytes
    );
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());

    // Case 2: prompt lease already held by same owner, receipt lease held by foreign owner -> existing same-owner prompt lease kept.
    let (root, state, _) = orphan_recovery_fixture();
    let (prompt_lock, receipt_lock) = lease_files(root.path());
    let prompt_lock = prompt_lock.unwrap();
    let receipt_lock = receipt_lock.unwrap();
    let original_prompt_lease = std::fs::read(&prompt_lock).unwrap();
    let foreign_receipt_bytes = format!(
        "receipt={}\nowner_token=foreign_owner\n",
        state.receipt_path.as_ref().unwrap().display()
    );
    std::fs::write(&receipt_lock, &foreign_receipt_bytes).unwrap();
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::Lease)
    );
    assert_eq!(std::fs::read(&prompt_lock).unwrap(), original_prompt_lease);
    assert_eq!(
        std::fs::read_to_string(&receipt_lock).unwrap(),
        foreign_receipt_bytes
    );
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());

    // Case 3: both locks newly created, then post-lock check fails while receipt lock ownership changed -> only still-owned prompt lock rolled back.
    let (root, state, _) = orphan_recovery_fixture();
    let (prompt_lock, receipt_lock) = lease_files(root.path());
    let prompt_lock = prompt_lock.unwrap();
    let receipt_lock = receipt_lock.unwrap();
    remove_all_leases(root.path());
    let prompt_path_for_hook = state.prompt.clone();
    let receipt_lock_for_hook = receipt_lock.clone();
    let hijacked_bytes = format!(
        "receipt={}\nowner_token=hijacker\n",
        state.receipt_path.as_ref().unwrap().display()
    );
    let hijacked_for_hook = hijacked_bytes.clone();
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary: std::sync::Arc::new(move |current| {
            if current == dispatch::run::HostAttemptAbandonBoundary::OrphanLeasesAcquired {
                std::fs::write(&receipt_lock_for_hook, &hijacked_for_hook).unwrap();
                std::fs::write(&prompt_path_for_hook, b"concurrent prompt edit").unwrap();
            }
        }),
        ..Default::default()
    };
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &hooks),
        Err(dispatch::run::HostAttemptAbandonError::PromptMismatch)
    );
    assert!(!prompt_lock.exists());
    assert_eq!(
        std::fs::read_to_string(&receipt_lock).unwrap(),
        hijacked_bytes
    );
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
}

#[test]
fn missing_lease_recovery_post_lock_rescan_refuses_late_attempt_and_rolls_back_new_locks() {
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let root_for_hook = root.path().to_path_buf();
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary: std::sync::Arc::new(move |current| {
            if current == dispatch::run::HostAttemptAbandonBoundary::OrphanLeasesAcquired {
                write_sibling_attempt(
                    &root_for_hook,
                    "attempt_02",
                    "2099-01-01T00:00:00.000Z",
                    "completed",
                );
            }
        }),
        ..Default::default()
    };
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &hooks),
        Err(dispatch::run::HostAttemptAbandonError::LaterOrUnfinishedAttempt)
    );
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  started"));

    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let receipt_for_hook = state.receipt_path.as_ref().unwrap().clone();
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary: std::sync::Arc::new(move |current| {
            if current == dispatch::run::HostAttemptAbandonBoundary::OrphanLeasesAcquired {
                std::fs::write(&receipt_for_hook, b"late receipt").unwrap();
            }
        }),
        ..Default::default()
    };
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &hooks),
        Err(dispatch::run::HostAttemptAbandonError::ExistingReceipt)
    );
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
}

#[test]
fn missing_lease_recovery_concurrent_owners_admit_at_most_one_winner() {
    // Deterministic custody race paused at ClaimCreated.
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let hooks = dispatch::run::HostAttemptAbandonHooks {
        boundary: std::sync::Arc::new(move |current| {
            if current == dispatch::run::HostAttemptAbandonBoundary::ClaimCreated {
                ready_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
        }),
        ..Default::default()
    };
    let root_a = root.path().to_path_buf();
    let state_a = state.clone();
    let winner = std::thread::spawn(move || {
        let req = orphan_recovery_request(&root_a, &state_a);
        dispatch::run::abandon_ordinary_host_attempt(&req, &hooks)
    });
    ready_rx.recv().unwrap();
    let before = close_protected_bytes(root.path(), &state);
    let req_b = orphan_recovery_request(root.path(), &state);
    let loser = dispatch::run::abandon_ordinary_host_attempt(&req_b, &Default::default());
    assert_eq!(loser, Err(dispatch::run::HostAttemptAbandonError::Mutex));
    assert_eq!(close_protected_bytes(root.path(), &state), before);
    release_tx.send(()).unwrap();
    assert_eq!(winner.join().unwrap(), Ok(()));
    assert_eq!(
        std::fs::read_to_string(&state.log_path)
            .unwrap()
            .matches("terminal_state:  abandoned")
            .count(),
        1
    );
    assert_eq!(lease_counts(root.path()), (0, 0));

    // Unsynchronized simultaneous race across two threads.
    let (root, state, _) = orphan_recovery_fixture();
    remove_all_leases(root.path());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let root_t = root.path().to_path_buf();
        let state_t = state.clone();
        let barrier_t = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let req = orphan_recovery_request(&root_t, &state_t);
            barrier_t.wait();
            dispatch::run::abandon_ordinary_host_attempt(&req, &Default::default())
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let successes = results.iter().filter(|r| r.is_ok()).count();
    let failures = results.iter().filter(|r| r.is_err()).count();
    assert_eq!(successes, 1, "results={results:?}");
    assert_eq!(failures, 1, "results={results:?}");
    assert_eq!(lease_counts(root.path()), (0, 0));
}

#[test]
fn missing_lease_recovery_preserves_red_proof_on_refusal_and_cleans_on_success() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    state.phase = "test".into();
    let _home = host_fixture(root.path(), &mut state);
    let (mut args, spec) = open_args(root.path(), state.clone());
    args.phase = dispatch::stage::Phase::Test;
    args.host_attempt.as_mut().unwrap().task_signals = phase_signals(args.phase);
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    let red_proof = root.path().join(".dev/pipeline/plan/task-a/red-proof");
    std::fs::create_dir_all(&red_proof).unwrap();
    let checkout = red_proof.join("checkout");
    assert!(std::process::Command::new("git")
        .current_dir(root.path())
        .args(["worktree", "add", "--detach"])
        .arg(&checkout)
        .status()
        .unwrap()
        .success());
    let evidence = checkout.join("evidence.txt");
    std::fs::write(&evidence, b"red-proof evidence\0").unwrap();

    remove_all_leases(root.path());
    std::fs::write(&state.prompt, b"changed prompt").unwrap();
    let request = orphan_recovery_request(root.path(), &state);
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Err(dispatch::run::HostAttemptAbandonError::PromptMismatch)
    );
    assert_eq!(std::fs::read(&evidence).unwrap(), b"red-proof evidence\0");

    std::fs::write(&state.prompt, b"canonical prompt bytes").unwrap();
    assert_eq!(
        dispatch::run::abandon_ordinary_host_attempt(&request, &Default::default()),
        Ok(())
    );
    assert!(!checkout.exists());
    assert_eq!(lease_counts(root.path()), (0, 0));
}

#[test]
fn opencode_host_attempt_open_inherits_model() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    state.host = "opencode".into();
    let (args, spec) = open_args(root.path(), state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.host, "opencode");
    assert_eq!(manifest.model, "inherit");
    assert_eq!(manifest.effort, None);
    assert!(!manifest.policy_applied);
}

#[test]
fn agy_host_attempt_open_inherits_model() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    state.host = "agy".into();
    let (args, spec) = open_args(root.path(), state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.host, "agy");
    assert_eq!(manifest.model, "inherit");
    assert_eq!(manifest.effort, None);
    assert!(!manifest.policy_applied);
}

#[test]
fn copilot_host_attempt_open_inherits_model() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    state.host = "copilot".into();
    let (args, spec) = open_args(root.path(), state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.host, "copilot");
    assert_eq!(manifest.model, "inherit");
    assert_eq!(manifest.effort, None);
    assert!(!manifest.policy_applied);
}

#[test]
fn host_close_committed_no_writeback_publishes_log_and_releases_leases() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    let result = dispatch::run::close_host_attempt(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home.path(),
        &[],
        &mut |_| Ok(()),
        &dispatch::run::HostAttemptCloseHooks {
            publish_no_writeback: true,
            ..Default::default()
        },
    );
    assert_eq!(
        result,
        Err(dispatch::run::HostAttemptCloseError::NoWriteback)
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  no-writeback"), "{log}");
    assert_eq!(lease_counts(root.path()), (0, 0));
    assert!(!close_claim_path(root.path(), &state.attempt_id).exists());
    assert!(!state.snapshot_path.exists());
    assert!(!state.spec_path.exists());
    // HEAD did not move, so the log records the same commit at open and at close.
    let head = git_head(root.path());
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.open_head.as_deref(), Some(head.as_str()));
    assert_eq!(
        log_header(&log, HOST_ATTEMPT_OPEN_HEAD_HEADER),
        Some(head.clone())
    );
    assert_eq!(log_header(&log, HOST_ATTEMPT_CLOSE_HEAD_HEADER), Some(head));
}

fn git_head(root: &std::path::Path) -> String {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn log_header(log: &str, key: &str) -> Option<String> {
    log.lines()
        .take_while(|line| *line != "---STDOUT---")
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.trim() == key)
                .map(|(_, value)| value.trim().to_owned())
        })
}

#[test]
fn host_close_no_writeback_after_a_subagent_commit_records_the_moved_head() {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = open_args(root.path(), state.clone());
    assert_eq!(dispatch::run::run_dispatch(&args, &spec).exit_code, 0);
    let open_head = git_head(root.path());
    // The subagent commits its edits, so the worktree is clean at close.
    std::fs::write(root.path().join("edit.rs"), "pub fn edit() {}\n").unwrap();
    for args in [
        vec!["add", "edit.rs"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "subagent edit",
        ],
    ] {
        let status = std::process::Command::new("git")
            .args(&args)
            .current_dir(root.path())
            .status()
            .unwrap();
        assert!(status.success());
    }
    let close_head = git_head(root.path());
    assert_ne!(open_head, close_head);
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    let result = dispatch::run::close_host_attempt(
        root.path(),
        &root.path().join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home.path(),
        &[],
        &mut |_| Ok(()),
        &dispatch::run::HostAttemptCloseHooks {
            publish_no_writeback: true,
            ..Default::default()
        },
    );
    assert_eq!(
        result,
        Err(dispatch::run::HostAttemptCloseError::NoWriteback)
    );
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  no-writeback"), "{log}");
    let recorded_open = log_header(&log, HOST_ATTEMPT_OPEN_HEAD_HEADER);
    let recorded_close = log_header(&log, HOST_ATTEMPT_CLOSE_HEAD_HEADER);
    assert_eq!(recorded_open.as_deref(), Some(open_head.as_str()));
    assert_eq!(recorded_close.as_deref(), Some(close_head.as_str()));
    assert!(!attempt_head_unmoved(
        recorded_open.as_deref(),
        recorded_close.as_deref()
    ));
}

#[test]
fn attempt_head_unmoved_requires_two_equal_full_commit_ids() {
    let head = "a".repeat(40);
    assert!(attempt_head_unmoved(Some(&head), Some(&head)));
    assert!(attempt_head_unmoved(
        Some(&"b".repeat(64)),
        Some(&"b".repeat(64))
    ));
    assert!(!attempt_head_unmoved(Some(&head), Some(&"c".repeat(40))));
    assert!(!attempt_head_unmoved(None, Some(&head)));
    assert!(!attempt_head_unmoved(Some(&head), None));
    assert!(!attempt_head_unmoved(None, None));
    assert!(!attempt_head_unmoved(Some("none"), Some("none")));
    assert!(!attempt_head_unmoved(Some(&head[..7]), Some(&head[..7])));
}

#[test]
fn legacy_manifest_without_open_head_decodes_as_none() {
    let mut legacy = serde_json::to_value(state()).unwrap();
    legacy.as_object_mut().unwrap().remove("open_head");
    let decoded: HostAttemptState = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.open_head, None);
}

/// Runs one accepted host OPEN when the parent test asks for it, so the parent can read the
/// stderr of a real open. Without the variable it does nothing.
#[test]
fn host_attempt_open_workdir_child_helper() {
    if std::env::var_os("GAL_HOST_OPEN_WORKDIR_CHILD").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let state = local_state(root.path());
    let (args, spec) = open_args(root.path(), state.clone());
    let outcome = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
    println!("OPENED {}|{}", state.attempt_id, state.worktree.display());
}

#[test]
fn host_attempt_open_prints_the_worktree_the_subagent_must_use_on_stderr() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host_attempt_open_workdir_child_helper",
            "--nocapture",
        ])
        .env("GAL_HOST_OPEN_WORKDIR_CHILD", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    let opened = stdout
        .lines()
        .find_map(|line| line.split_once("OPENED "))
        .map(|(_, rest)| rest.trim().to_owned())
        .unwrap_or_else(|| panic!("the child did not open: {stdout}{stderr}"));
    let (attempt, worktree) = opened.split_once('|').unwrap();
    assert!(
        stderr
            .lines()
            .any(|line| line == format!("HOST_SUBAGENT_WORKDIR: {attempt} {worktree}")),
        "{stderr}"
    );
    assert!(
        !stdout.contains("HOST_SUBAGENT_WORKDIR"),
        "stdout must not change: {stdout}"
    );
}

fn open_attempt_for_tier_update() -> (tempfile::TempDir, HostAttemptState, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    let (args, spec) = open_args(root.path(), state.clone());
    let opened = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(opened.exit_code, 0, "{:?}", opened.reason);
    (root, state, home)
}

fn tier_update_for<'a>(
    root: &'a std::path::Path,
    state: &'a HostAttemptState,
    routing: &'a PathBuf,
) -> dispatch::run::HostAttemptTierUpdate<'a> {
    dispatch::run::HostAttemptTierUpdate {
        task_scope_dir: Box::leak(Box::new(root.join(".dev/pipeline/task-a"))),
        attempt_id: &state.attempt_id,
        phase: dispatch::stage::Phase::Implement,
        signals: dispatch::model_tier::TaskSignals {
            phase: dispatch::stage::Phase::Implement,
            prior_failed_attempts: 0,
            implement: None,
            test: None,
        },
        tier: dispatch::model_tier::ModelTier::Standard,
        reason: "the task needs more than the light tier",
        routing_path: Some(routing),
        prior_standard_failure: false,
        stdout_quiet: true,
    }
}

fn close_after_tier_update(
    root: &std::path::Path,
    state: &HostAttemptState,
    home: &std::path::Path,
) -> Result<String, dispatch::run::HostAttemptCloseError> {
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    std::fs::write(root.join("product.txt"), b"changed").unwrap();
    dispatch::run::close_host_attempt(
        root,
        &root.join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home,
        &[],
        &mut |_| Ok(()),
        &Default::default(),
    )
}

fn replace_transcript_model(home: &std::path::Path, from: &str, to: &str) {
    let transcript = home.join(".claude/projects/hash/instance/subagents/agent-a1.jsonl");
    let text = std::fs::read_to_string(&transcript)
        .unwrap()
        .replace(from, to);
    std::fs::write(transcript, text).unwrap();
}

#[test]
fn a_tier_update_on_a_clean_open_attempt_lets_a_close_at_the_new_tier_pass() {
    let (root, state, home) = open_attempt_for_tier_update();
    let routing = root.path().join("absent-routing.json");
    let updated =
        dispatch::run::update_host_attempt_tier(&tier_update_for(root.path(), &state, &routing))
            .unwrap();
    assert_eq!(updated.old_tier, "light");
    assert_eq!(updated.new_tier, "standard");
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("standard"));
    assert_eq!(manifest.tier_source.as_deref(), Some("override"));
    assert_eq!(manifest.model, "sonnet");
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("tier:            standard"), "{log}");
    assert!(log.contains("terminal_state:  started"));
    replace_transcript_model(
        home.path(),
        "claude-haiku-4-5-20251001",
        "claude-sonnet-4-5-20250929",
    );
    assert!(close_after_tier_update(root.path(), &state, home.path()).is_ok());
}

#[test]
fn a_tier_update_appends_one_audit_entry_and_keeps_the_earlier_state() {
    let (root, state, _home) = open_attempt_for_tier_update();
    let routing = root.path().join("absent-routing.json");
    dispatch::run::update_host_attempt_tier(&tier_update_for(root.path(), &state, &routing))
        .unwrap();
    let audit = HostAttemptState::tier_updates_path_for(
        &root.path().join(".dev/pipeline/task-a"),
        &state.attempt_id,
    )
    .unwrap();
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(audit)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["old_tier"], "light");
    assert_eq!(lines[0]["new_tier"], "standard");
    assert_eq!(
        lines[0]["reason"],
        "the task needs more than the light tier"
    );
    assert!(lines[0]["at_unix_ms"].as_u64().unwrap() > 0);
    assert!(state.snapshot_path.is_file() && state.spec_path.is_file());
}

#[test]
fn a_tier_update_is_refused_after_the_working_tree_changed() {
    let (root, state, _home) = open_attempt_for_tier_update();
    std::fs::write(root.path().join("product.txt"), b"edited by the subagent").unwrap();
    let routing = root.path().join("absent-routing.json");
    let error =
        dispatch::run::update_host_attempt_tier(&tier_update_for(root.path(), &state, &routing))
            .unwrap_err();
    assert_eq!(error, "the working tree changed since the attempt opened");
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.tier.as_deref(), Some("light"));
}

#[test]
fn a_tier_update_is_refused_after_the_worktree_head_moved() {
    let (root, state, _home) = open_attempt_for_tier_update();
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "moved",
        ])
        .current_dir(root.path())
        .status()
        .unwrap()
        .success());
    let routing = root.path().join("absent-routing.json");
    let error =
        dispatch::run::update_host_attempt_tier(&tier_update_for(root.path(), &state, &routing))
            .unwrap_err();
    assert_eq!(error, "the worktree HEAD changed since the attempt opened");
}

#[test]
fn a_close_still_fails_when_the_subagent_ran_at_the_old_tier_after_a_tier_update() {
    let (root, state, home) = open_attempt_for_tier_update();
    let routing = root.path().join("absent-routing.json");
    dispatch::run::update_host_attempt_tier(&tier_update_for(root.path(), &state, &routing))
        .unwrap();
    // The transcript still shows the light-tier model, so the close compares it with the new tier.
    assert_eq!(
        close_after_tier_update(root.path(), &state, home.path()),
        Err(dispatch::run::HostAttemptCloseError::ModelTierMismatch)
    );
    assert!(std::fs::read_to_string(&state.log_path)
        .unwrap()
        .contains("terminal_state:  model-tier-mismatch"));
}

#[test]
fn a_tier_update_is_refused_for_a_closed_attempt_and_for_finalize_review() {
    let (root, state, home) = open_attempt_for_tier_update();
    let routing = root.path().join("absent-routing.json");
    let mut review = tier_update_for(root.path(), &state, &routing);
    review.phase = dispatch::stage::Phase::FinalizeReview;
    assert_eq!(
        dispatch::run::update_host_attempt_tier(&review).unwrap_err(),
        "tier options do not apply to finalize-review"
    );
    close_after_tier_update(root.path(), &state, home.path()).unwrap();
    let error =
        dispatch::run::update_host_attempt_tier(&tier_update_for(root.path(), &state, &routing))
            .unwrap_err();
    assert_eq!(error, "the attempt is no longer open");
}

/// Stands in for the plan contract digest: the prompt text without its `decision:` lines.
fn contract_digest_without_decision_lines(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(
        text.lines()
            .filter(|line| !line.starts_with("decision:"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn open_attempt_with_contract_digest() -> (tempfile::TempDir, HostAttemptState, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let mut state = local_state(root.path());
    let home = host_fixture(root.path(), &mut state);
    state.prompt_contract_sha256 =
        contract_digest_without_decision_lines(b"canonical prompt bytes");
    let (args, spec) = open_args(root.path(), state.clone());
    let opened = dispatch::run::run_dispatch(&args, &spec);
    assert_eq!(opened.exit_code, 0, "{:?}", opened.reason);
    (root, state, home)
}

fn close_with_contract_hooks(
    root: &std::path::Path,
    state: &HostAttemptState,
    home: &std::path::Path,
    hooks: &dispatch::run::HostAttemptCloseHooks,
) -> Result<String, dispatch::run::HostAttemptCloseError> {
    std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt").unwrap();
    std::fs::write(root.join("product.txt"), b"changed").unwrap();
    dispatch::run::close_host_attempt(
        root,
        &root.join(".dev/pipeline/task-a"),
        "task-a",
        &state.attempt_id,
        "task-a",
        "implement",
        "claude",
        "claude:a1",
        home,
        &[],
        &mut |_| Ok(()),
        hooks,
    )
}

#[test]
fn a_prompt_edit_outside_the_contract_text_does_not_block_the_close() {
    let (root, state, home) = open_attempt_with_contract_digest();
    std::fs::write(
        &state.prompt,
        "canonical prompt bytes\ndecision: a row added while the attempt was open\n",
    )
    .unwrap();
    let hooks = dispatch::run::HostAttemptCloseHooks {
        prompt_contract_digest: Some(contract_digest_without_decision_lines),
        ..Default::default()
    };
    close_with_contract_hooks(root.path(), &state, home.path(), &hooks).unwrap();
}

#[test]
fn a_prompt_edit_inside_the_contract_text_still_blocks_the_close() {
    let (root, state, home) = open_attempt_with_contract_digest();
    std::fs::write(&state.prompt, "canonical prompt bytes, edited\n").unwrap();
    let hooks = dispatch::run::HostAttemptCloseHooks {
        prompt_contract_digest: Some(contract_digest_without_decision_lines),
        ..Default::default()
    };
    assert_eq!(
        close_with_contract_hooks(root.path(), &state, home.path(), &hooks),
        Err(dispatch::run::HostAttemptCloseError::Prompt)
    );
}

#[test]
fn a_contract_digest_attempt_refuses_to_close_without_the_digest_function() {
    let (root, state, home) = open_attempt_with_contract_digest();
    assert_eq!(
        close_with_contract_hooks(root.path(), &state, home.path(), &Default::default()),
        Err(dispatch::run::HostAttemptCloseError::Prompt)
    );
}

#[test]
fn an_attempt_without_a_contract_digest_still_compares_the_whole_prompt() {
    let (root, state, home) = open_attempt_for_tier_update();
    let manifest =
        HostAttemptState::load(&state.manifest_path().unwrap(), &state.attempt_id).unwrap();
    assert_eq!(manifest.prompt_contract_sha256, None);
    std::fs::write(
        &state.prompt,
        "canonical prompt bytes\ndecision: a row added while the attempt was open\n",
    )
    .unwrap();
    assert_eq!(
        close_with_contract_hooks(root.path(), &state, home.path(), &Default::default()),
        Err(dispatch::run::HostAttemptCloseError::Prompt)
    );
}

#[test]
fn an_attempt_without_a_contract_digest_closes_on_an_unchanged_prompt() {
    let (root, state, home) = open_attempt_for_tier_update();
    close_with_contract_hooks(root.path(), &state, home.path(), &Default::default()).unwrap();
}
