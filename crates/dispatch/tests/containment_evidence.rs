//! Integration tests for containment evidence emission on unmeasurable reads and sibling snapshots.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

use dispatch::dispatch::{
    run_contained_regression, spawn_executor, spawn_executor_with_context, AttemptContext,
    RegressionProcessRequest, RegressionTerminationReason, SpawnConfig, TerminalState,
};

/// Timing-bounded cases compete for CPU with process-tree cases, so every test here runs one at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn regression_reports_launch_exit_and_rejected_start() {
    let _serial = serial();
    let dir = TempDir::new().unwrap();
    let stdout_path = dir.path().join("out");
    let stdout = fs::File::create(&stdout_path).unwrap();
    let stderr = fs::File::create(dir.path().join("err")).unwrap();
    let args = vec!["test".to_string(), "--help".to_string()];
    let request = RegressionProcessRequest::new(dir.path(), &args, &stdout, &stderr);
    let mut calls = 0;
    let result = run_contained_regression(&request, &mut |identity| {
        calls += 1;
        assert_ne!(identity.pid(), 0);
        Ok(())
    });
    assert_eq!(calls, 1);
    assert!(result.process().is_some());
    assert_eq!(result.outcome().exit_code(), Some(Some(0)));
    assert!(!fs::read(&stdout_path).unwrap().is_empty());

    let result =
        run_contained_regression(&request, &mut |_| Err(std::io::Error::other("rejected")));
    assert!(result.process().is_some());
    assert_eq!(
        result.outcome().termination_reason(),
        Some(RegressionTerminationReason::StartEvidenceRejected)
    );
}

fn init_git_repo_with_commit(path: &Path) {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .expect("git must be runnable");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test Runner"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(path.join("file.txt"), "initial content\n").expect("failed to write initial file");
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "initial commit"]);
}

#[test]
fn red_proof_cleanup_removes_only_registered_task_worktrees() {
    let _serial = serial();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let red_proof = repo.join(".dev/pipeline/example-plan/TASK-EXAMPLE/red-proof");
    fs::create_dir_all(&red_proof).unwrap();
    fs::write(red_proof.join("probe.txt"), "evidence").unwrap();
    let paths = [
        red_proof.join("one"),
        red_proof.join("two"),
        tmp.path().join("outside"),
    ];
    for path in &paths {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "add", "--detach"])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let removed =
        dispatch::run::remove_red_proof_worktrees(&repo, "example-plan", "TASK-EXAMPLE").unwrap();
    assert_eq!(removed.len(), 2);
    assert!(!paths[0].exists() && !paths[1].exists());
    assert!(paths[2].exists());
    assert_eq!(
        fs::read_to_string(red_proof.join("probe.txt")).unwrap(),
        "evidence"
    );
    assert!(dispatch::run::remove_red_proof_worktrees(&repo, "..", "TASK-EXAMPLE").is_err());
}

#[test]
fn red_proof_cleanup_removes_deeply_nested_worktree() {
    let _serial = serial();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let checkout = repo.join(".dev/pipeline/example-plan/TASK-EXAMPLE/red-proof/deep");
    fs::create_dir_all(checkout.parent().unwrap()).unwrap();
    let output = Command::new("git")
        .current_dir(&repo)
        .args(["worktree", "add", "--detach"])
        .arg(&checkout)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut nested = checkout.clone();
    while nested.to_string_lossy().len() <= 300 {
        nested.push("nested_directory_for_long_path");
    }
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("file.txt"), "content").unwrap();

    let removed =
        dispatch::run::remove_red_proof_worktrees(&repo, "example-plan", "TASK-EXAMPLE").unwrap();
    assert_eq!(removed.len(), 1);
    assert!(!checkout.exists());
}

#[test]
fn red_proof_cleanup_reports_locked_worktree_and_keeps_evidence() {
    let _serial = serial();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let red_proof = repo.join(".dev/pipeline/example-plan/TASK-EXAMPLE/red-proof");
    fs::create_dir_all(&red_proof).unwrap();
    fs::write(red_proof.join("probe.txt"), "evidence").unwrap();
    let checkout = red_proof.join("locked");
    for args in [
        vec!["worktree", "add", "--detach"],
        vec!["worktree", "lock"],
    ] {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .arg(&checkout)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let error = dispatch::run::remove_red_proof_worktrees(&repo, "example-plan", "TASK-EXAMPLE")
        .unwrap_err();
    assert!(error.contains("locked"), "{error}");
    assert!(checkout.exists());
    assert_eq!(
        fs::read_to_string(red_proof.join("probe.txt")).unwrap(),
        "evidence"
    );
}

#[test]
fn bound_test_dispatch_cleans_after_exit_timeout_and_reports_removal_failure() {
    let _serial = serial();
    use dispatch::{cli::DispatchArgs, run::run_dispatch_with_context, stage::Phase};
    struct RestoreEnvironment {
        path: Option<std::ffi::OsString>,
        anthropic_api_key: Option<std::ffi::OsString>,
    }

    impl Drop for RestoreEnvironment {
        fn drop(&mut self) {
            if let Some(path) = self.path.take() {
                std::env::set_var("PATH", path);
            } else {
                std::env::remove_var("PATH");
            }
            if let Some(key) = self.anthropic_api_key.take() {
                std::env::set_var("ANTHROPIC_API_KEY", key);
            } else {
                std::env::remove_var("ANTHROPIC_API_KEY");
            }
        }
    }

    let old_path = std::env::var_os("PATH");
    let _restore_environment = RestoreEnvironment {
        path: old_path.clone(),
        anthropic_api_key: std::env::var_os("ANTHROPIC_API_KEY"),
    };
    std::env::set_var("ANTHROPIC_API_KEY", "test-key");
    for scenario in ["success", "timeout", "locked"] {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&bin).unwrap();
        init_git_repo_with_commit(&repo);
        let prompt = repo.join(".dev/plans/example-plan.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::write(&prompt, "plan").unwrap();
        let red_proof = repo.join(".dev/pipeline/example-plan/TASK-EXAMPLE/red-proof");
        fs::create_dir_all(&red_proof).unwrap();
        fs::write(red_proof.join("probe.txt"), "evidence").unwrap();
        let checkout = red_proof.join("checkout");
        let second = red_proof.join("second");
        let outside = tmp.path().join("outside");
        for path in [&checkout, &second, &outside] {
            let output = Command::new("git")
                .current_dir(&repo)
                .args(["worktree", "add", "--detach"])
                .arg(path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        if scenario == "locked" {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(["worktree", "lock"])
                .arg(&checkout)
                .status()
                .unwrap()
                .success());
        }
        #[cfg(windows)]
        fs::write(bin.join("claude.cmd"), format!("@echo off\r\necho %CARGO_TARGET_DIR%>.dev\\pipeline\\example-plan\\TASK-EXAMPLE\\red-proof\\target.txt\r\necho receipt>.dev\\pipeline\\result.receipt.md\r\n{}\r\n", if scenario == "timeout" { "ping -n 6 127.0.0.1 >nul" } else { "exit /b 0" })).unwrap();
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = bin.join("claude");
            fs::write(&file, format!("#!/bin/sh\nprintf '%s' \"$CARGO_TARGET_DIR\" > .dev/pipeline/example-plan/TASK-EXAMPLE/red-proof/target.txt\nprintf receipt > .dev/pipeline/result.receipt.md\n{}\n", if scenario == "timeout" { "sleep 6" } else { "exit 0" })).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut paths = vec![bin];
        if let Some(old_path) = old_path.as_ref() {
            paths.extend(std::env::split_paths(old_path));
        }
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        let routing = tmp.path().join("routing.json");
        fs::write(&routing, r#"{"executorRouting":{"executors":{"claude":"sonnet"},"pipeline":{"TESTER":{"executor":"claude"}}}}"#).unwrap();
        let args = DispatchArgs {
            phase: Phase::Test,
            task: "TASK-EXAMPLE".into(),
            workdir: repo.clone(),
            routing_path: Some(routing),
            timeout_secs: if scenario == "timeout" { 1 } else { 30 },
            receipt_path: Some(repo.join(".dev/pipeline/result.receipt.md")),
            stdout_quiet: true,
            ..DispatchArgs::default()
        };
        let outcome = run_dispatch_with_context(
            &args,
            "test",
            Some(&AttemptContext::default().with_canonical_prompt(prompt)),
        );
        assert_eq!(
            checkout.exists(),
            scenario == "locked",
            "{scenario}: {:?}",
            outcome.reason
        );
        assert_eq!(second.exists(), scenario == "locked");
        assert!(outside.exists());
        assert_eq!(
            fs::read_to_string(red_proof.join("probe.txt")).unwrap(),
            "evidence"
        );
        let target = fs::read_to_string(red_proof.join("target.txt")).unwrap();
        let receipt = fs::read_to_string(repo.join(".dev/pipeline/result.receipt.md")).unwrap();
        let receipt = receipt
            .strip_suffix("\r\n")
            .or_else(|| receipt.strip_suffix('\n'))
            .unwrap_or(&receipt);
        assert_eq!(receipt, "receipt");
        let expected_root = repo.canonicalize().unwrap();
        #[cfg(windows)]
        let expected_root = {
            let text = expected_root.to_string_lossy().into_owned();
            let plain = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{rest}")
            } else if let Some(rest) = text.strip_prefix(r"\\?\") {
                rest.to_string()
            } else {
                text
            };
            std::path::PathBuf::from(plain)
        };
        assert_eq!(
            std::path::Path::new(target.trim()),
            expected_root.join(".dev/pipeline/example-plan/cargo-target-base")
        );
        if scenario == "locked" {
            assert_ne!(outcome.exit_code, 0);
            assert!(outcome
                .reason
                .unwrap()
                .contains("red-proof cleanup failed:"));
            assert!(fs::read_dir(repo.join(dispatch::dispatch::LEASE_ROOT))
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "lock")));
        } else if scenario == "success" {
            assert_eq!(outcome.exit_code, 0, "{:?}", outcome.reason);
        } else {
            assert_ne!(outcome.exit_code, 0);
        }
    }
}

fn test_config(
    tmp: &TempDir,
    executor: &str,
    args: Vec<&str>,
    phase: &str,
    timeout_secs: u64,
) -> SpawnConfig {
    SpawnConfig {
        executor: executor.to_string(),
        executor_args: args.iter().map(|s| s.to_string()).collect(),
        spec: phase.to_string(),
        workdir: tmp.path().to_path_buf(),
        timeout_secs,
        task_id: "T-TEST".to_string(),
        phase: phase.to_string(),
        actual_model: "test-model".to_string(),
        log_dir: tmp
            .path()
            .join(".dev/pipeline")
            .join(gal_foundation::time::utc_date_compact())
            .join("test-direct"),
        receipt_path: None,
        contract_provenance: None,
    }
}

#[test]
fn workdir_change_identifies_bound_test_probe_directory() {
    let _serial = serial();
    for (phase, bound, raw) in [
        ("test", true, false),
        ("audit", true, false),
        ("test", false, false),
        ("test", false, true),
    ] {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);
        let prompt = repo.join(".dev/plans/example-plan.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::write(&prompt, "plan").unwrap();

        #[cfg(target_os = "windows")]
        let (executor, args) = ("cmd", vec!["/C", "echo changed>file.txt"]);
        #[cfg(not(target_os = "windows"))]
        let (executor, args) = ("sh", vec!["-c", "printf changed > file.txt"]);
        let mut cfg = test_config(&tmp, executor, args, phase, 30);
        cfg.workdir = repo;
        cfg.task_id = "TASK-EXAMPLE".to_owned();
        let context = if bound {
            AttemptContext::default().with_canonical_prompt(prompt)
        } else {
            AttemptContext::default()
        };
        let (result, _) = spawn_executor_with_context(&cfg, (!raw).then_some(&context)).unwrap();
        if !raw {
            assert_eq!(result.terminal_state, TerminalState::WorkdirChanged);
            assert!(result.stderr.contains("file.txt"), "{}", result.stderr);
        }
        let probe = ".dev/pipeline/example-plan/TASK-EXAMPLE/red-proof/";
        assert_eq!(result.stderr.contains(probe), phase == "test" && bound);
        if phase != "test" || !bound {
            assert!(!result.stderr.contains("suggested probe path:"));
        }
    }
}

#[test]
fn spawn_executor_unmeasurable_assigned_read_reaches_evidence() {
    let _serial = serial();
    let tmp = TempDir::new().expect("failed to create temp dir");
    let main_repo = tmp.path().join("main");
    fs::create_dir_all(&main_repo).expect("failed to create main repo dir");
    init_git_repo_with_commit(&main_repo);

    let receipt = tmp.path().join("receipt.txt");
    let git_head = main_repo.join(".git").join("HEAD");

    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec![
            "/C".to_string(),
            format!(
                "echo verified receipt>{} & del /f /q {}",
                receipt.display(),
                git_head.display()
            ),
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = (
        "sh",
        vec![
            "-c".to_string(),
            format!(
                "printf '%s' 'verified receipt' > '{}' && rm -f '{}'",
                receipt.display(),
                git_head.display()
            ),
        ],
    );

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "implement",
        30,
    );
    cfg.workdir = main_repo.clone();
    cfg.receipt_path = Some(receipt);

    let result = spawn_executor(&cfg).expect("spawn_executor must return result");

    assert_ne!(
        result.terminal_state,
        TerminalState::NoWriteback,
        "unmeasurable assigned read must not classify as no-writeback"
    );
    assert!(
        result.stderr.contains("worktree containment evidence"),
        "unmeasurable read must reach evidence without a sibling change"
    );
}

#[test]
fn spawn_executor_unmeasurable_sibling_snapshot_reaches_evidence() {
    let _serial = serial();
    let tmp = TempDir::new().expect("failed to create temp dir");
    let main_repo = tmp.path().join("main");
    fs::create_dir_all(&main_repo).expect("failed to create main repo dir");
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    fs::remove_dir_all(&wt2).expect("failed to remove sibling directory");

    let receipt = tmp.path().join("receipt.txt");
    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec![
            "/C".to_string(),
            format!("echo verified receipt>{}", receipt.display()),
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = (
        "sh",
        vec![
            "-c".to_string(),
            format!("printf '%s' 'verified receipt' > '{}'", receipt.display()),
        ],
    );

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "implement",
        30,
    );
    cfg.workdir = main_repo.clone();
    cfg.receipt_path = Some(receipt);

    let result = spawn_executor(&cfg).expect("spawn_executor must return result");

    assert!(
        result.stderr.contains("worktree containment evidence"),
        "unmeasurable read must reach evidence without a sibling change"
    );
}

#[test]
fn spawn_executor_sibling_diff_exceeding_line_cap_emits_truncation_marker() {
    let _serial = serial();
    let tmp = TempDir::new().expect("failed to create temp dir");
    let main_repo = tmp.path().join("main");
    fs::create_dir_all(&main_repo).expect("failed to create main repo dir");
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    let receipt = tmp.path().join("receipt.txt");
    #[cfg(target_os = "windows")]
    let mut cmd_str = format!("echo verified receipt>{}", receipt.display());
    #[cfg(target_os = "windows")]
    for i in 0..25 {
        cmd_str.push_str(&format!(" & echo test>{}\\extra_{i}.txt", wt2.display()));
    }
    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C".to_string(), cmd_str]);

    #[cfg(not(target_os = "windows"))]
    let mut sh_str = format!("printf '%s' 'verified receipt' > '{}'", receipt.display());
    #[cfg(not(target_os = "windows"))]
    for i in 0..25 {
        sh_str.push_str(&format!(
            " && printf '%s' 'test' > '{}/extra_{i}.txt'",
            wt2.display()
        ));
    }
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c".to_string(), sh_str]);

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "implement",
        30,
    );
    cfg.workdir = main_repo.clone();
    cfg.receipt_path = Some(receipt);

    let result = spawn_executor(&cfg).expect("spawn_executor must return result");

    assert!(
        result.stderr.contains("worktree containment evidence"),
        "sibling change must reach containment evidence"
    );
    assert!(
        result.stderr.contains("truncated"),
        "per-worktree line cap must emit a truncation marker"
    );
}

#[test]
fn spawn_executor_assigned_workdir_evidence_carries_diff_lines() {
    let _serial = serial();
    let tmp = TempDir::new().expect("failed to create temp dir");
    let main_repo = tmp.path().join("main");
    fs::create_dir_all(&main_repo).expect("failed to create main repo dir");
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    fs::remove_dir_all(&wt2).expect("failed to remove sibling directory");

    let receipt = tmp.path().join("receipt.txt");
    let new_file = main_repo.join("created_by_executor.txt");

    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec![
            "/C".to_string(),
            format!(
                "echo verified receipt>{} & echo payload>{}",
                receipt.display(),
                new_file.display()
            ),
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = (
        "sh",
        vec![
            "-c".to_string(),
            format!(
                "printf '%s' 'verified receipt' > '{}' && printf '%s' 'payload' > '{}'",
                receipt.display(),
                new_file.display()
            ),
        ],
    );

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "implement",
        30,
    );
    cfg.workdir = main_repo.clone();
    cfg.receipt_path = Some(receipt);

    let result = spawn_executor(&cfg).expect("spawn_executor must return result");

    assert!(
        result.stderr.contains("worktree containment evidence"),
        "containment evidence must be emitted"
    );
    assert!(
        !result.stderr.contains("diff item")
            && result.stderr.contains("+?? created_by_executor.txt"),
        "assigned workdir evidence must carry diff lines not a count"
    );
}

#[test]
#[ignore = "subprocess fixture selected only by bounded regression cases"]
fn bounded_regression_fixture() {
    let Ok(mode) = std::env::var("GAL_BOUNDED_FIXTURE_MODE") else {
        return;
    };
    let marker = std::env::var_os("GAL_BOUNDED_FIXTURE_MARKER").unwrap();
    match mode.as_str() {
        "sleep" => {
            fs::write(&marker, std::process::id().to_string()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
        "descendant" => {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "bounded_regression_fixture", "--ignored"])
                .env("GAL_BOUNDED_FIXTURE_MODE", "sleep")
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !Path::new(&marker).exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(Path::new(&marker).exists());
            drop(child);
        }
        "environment" => fs::write(
            &marker,
            std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .as_bytes(),
        )
        .unwrap(),
        _ => panic!("unknown fixture mode"),
    }
}

#[cfg(unix)]
#[test]
#[ignore = "native supervisor fixture selected by evidence driver"]
fn bounded_regression_native_supervisor() {
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};

    let executable = std::path::PathBuf::from(std::env::var_os("GAL_NATIVE_PROGRAM").unwrap());
    let expected_hash = std::env::var("GAL_NATIVE_PROGRAM_SHA256").unwrap();
    let actual_hash = format!("{:x}", Sha256::digest(fs::read(&executable).unwrap()));
    assert_eq!(actual_hash, expected_hash);
    let case = std::env::var("GAL_NATIVE_CASE").unwrap();
    assert!(case.contains("test_time_unix"));
    let output_dir = std::path::PathBuf::from(std::env::var_os("GAL_NATIVE_OUTPUT_DIR").unwrap());
    let stdout = fs::File::create(output_dir.join("stdout.out")).unwrap();
    let stderr = fs::File::create(output_dir.join("stderr.out")).unwrap();
    let args = vec!["--exact".to_owned(), case.clone(), "--nocapture".to_owned()];
    let environment: Vec<_> = std::env::vars_os().collect();
    let started = Instant::now();
    let request = RegressionProcessRequest::new(&output_dir, &args, &stdout, &stderr)
        .with_program(&executable, &actual_hash)
        .with_environment(&environment)
        .with_deadlines(
            started,
            started + Duration::from_secs(290),
            started + Duration::from_secs(295),
        );
    let result = run_contained_regression(&request, &mut |identity| {
        println!("native_start_identity={identity:?}");
        Ok(())
    });
    println!("native_program={}\nnative_program_sha256={actual_hash}\nnative_case={case}\nnative_result={result:?}", executable.display());
    assert_eq!(result.outcome().exit_code(), Some(Some(0)), "{result:?}");
}

#[cfg(any(windows, unix))]
fn bounded_regression_case(
    mode: &str,
    stop_ms: u64,
    cleanup_ms: u64,
    cancel: bool,
    delay_ms: u64,
) -> (
    dispatch::dispatch::RegressionProcessResult,
    TempDir,
    Option<std::time::Duration>,
) {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let dir = TempDir::new().unwrap();
    let executable = std::env::current_exe().unwrap();
    let digest = format!("{:x}", Sha256::digest(fs::read(&executable).unwrap()));
    let stdout = fs::File::create(dir.path().join("stdout.out")).unwrap();
    let stderr = fs::File::create(dir.path().join("stderr.out")).unwrap();
    let args = vec![
        "--exact".into(),
        "bounded_regression_fixture".into(),
        "--ignored".into(),
    ];
    let mut environment: Vec<_> = std::env::vars_os().collect();
    environment.retain(|(key, _)| {
        key != "GAL_BOUNDED_FIXTURE_MODE" && key != "GAL_BOUNDED_FIXTURE_MARKER"
    });
    environment.push(("GAL_BOUNDED_FIXTURE_MODE".into(), mode.into()));
    environment.push((
        "GAL_BOUNDED_FIXTURE_MARKER".into(),
        dir.path().join("marker").into_os_string(),
    ));
    // Start the clock after fixture setup so a slow executable hash cannot consume the deadline.
    let started = Instant::now();
    let cancelled = AtomicBool::new(false);
    let request = RegressionProcessRequest::new(dir.path(), &args, &stdout, &stderr)
        .with_program(&executable, &digest)
        .with_environment(&environment)
        .with_deadlines(
            started,
            started + Duration::from_millis(stop_ms),
            started + Duration::from_millis(cleanup_ms),
        )
        .with_cancellation(&cancelled);
    let signaled = std::cell::Cell::new(None);
    let result = run_contained_regression(&request, &mut |_| {
        cancelled.store(cancel, Ordering::Release);
        if cancel {
            signaled.set(Some(Instant::now()));
        }
        std::thread::sleep(Duration::from_millis(delay_ms));
        Ok(())
    });
    // Time from the cancellation signal to the confirmed result.
    let after_cancel = signaled.get().map(|at: Instant| at.elapsed());
    (result, dir, after_cancel)
}

#[test]
#[cfg(windows)]
fn bounded_regression_deadline_and_cancellation_confirm_cleanup() {
    let _serial = serial();
    // Deadline case: stop 300 ms after the budget starts, cleanup by 2000 ms.
    const STOP_MS: u64 = 300;
    const CLEANUP_MS: u64 = 2000;
    for cancel in [false, true] {
        // The budget starts before launch, but the cancellation signal can only
        // be raised after launch. Under load, launch alone can pass 300 ms and
        // the deadline then wins the race. The cancelled run therefore keeps its
        // stop deadline out of reach and is held to the same 1700 ms cleanup
        // window, counted from the cancellation signal itself.
        let (stop_ms, cleanup_ms) = if cancel {
            (10_000, 12_000)
        } else {
            (STOP_MS, CLEANUP_MS)
        };
        let (result, _, after_cancel) =
            bounded_regression_case("sleep", stop_ms, cleanup_ms, cancel, 0);
        assert_eq!(
            result.outcome().termination_reason(),
            Some(if cancel {
                RegressionTerminationReason::Cancelled
            } else {
                RegressionTerminationReason::Deadline
            })
        );
        assert!(result.process().is_some());
        assert!(result.duration_ms() <= cleanup_ms, "{result:?}");
        if cancel {
            let after_cancel = after_cancel.expect("cancellation was signaled");
            assert!(
                after_cancel <= std::time::Duration::from_millis(CLEANUP_MS - STOP_MS),
                "cancelled run took {after_cancel:?} after the signal: {result:?}"
            );
        }
    }
}

#[test]
#[cfg(windows)]
fn bounded_regression_normal_exit_confirms_descendants_and_environment() {
    let _serial = serial();
    for mode in ["descendant", "environment"] {
        let (result, dir, _) = bounded_regression_case(mode, 4000, 5000, false, 0);
        assert_eq!(result.outcome().exit_code(), Some(Some(0)), "{result:?}");
        assert!(result.duration_ms() <= 5000);
        assert!(dir.path().join("marker").is_file());
        if mode == "environment" {
            assert_eq!(
                Path::new(&fs::read_to_string(dir.path().join("marker")).unwrap())
                    .canonicalize()
                    .unwrap(),
                dir.path().canonicalize().unwrap()
            );
        }
    }
}

#[test]
#[cfg(windows)]
fn bounded_regression_setup_and_late_cleanup_cannot_pass() {
    let _serial = serial();
    let (result, _, _) = bounded_regression_case("sleep", 0, 500, false, 0);
    assert!(result.process().is_none());
    assert_eq!(
        result.outcome().termination_reason(),
        Some(RegressionTerminationReason::Deadline)
    );
    let (result, _, _) = bounded_regression_case("sleep", 1000, 1200, false, 1250);
    assert_eq!(
        result.outcome().failure_stage(),
        Some(dispatch::dispatch::RegressionFailureStage::Cleanup)
    );
    assert!(result.outcome().exit_code().is_none());
}

#[cfg(windows)]
#[test]
fn bounded_regression_stops_while_start_evidence_is_blocked() {
    let _serial = serial();
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    let dir = TempDir::new().unwrap();
    let exe = std::env::current_exe().unwrap();
    let digest = format!("{:x}", Sha256::digest(fs::read(&exe).unwrap()));
    let out = fs::File::create(dir.path().join("out")).unwrap();
    let err = fs::File::create(dir.path().join("err")).unwrap();
    let args = vec![
        "--exact".into(),
        "bounded_regression_fixture".into(),
        "--ignored".into(),
    ];
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(key, _)| key != "GAL_BOUNDED_FIXTURE_MODE" && key != "GAL_BOUNDED_FIXTURE_MARKER")
        .collect();
    env.push(("GAL_BOUNDED_FIXTURE_MODE".into(), "sleep".into()));
    env.push((
        "GAL_BOUNDED_FIXTURE_MARKER".into(),
        dir.path().join("marker").into_os_string(),
    ));
    let start = Instant::now();
    let request = RegressionProcessRequest::new(dir.path(), &args, &out, &err)
        .with_program(&exe, &digest)
        .with_environment(&env)
        .with_deadlines(
            start,
            start + Duration::from_millis(1500),
            start + Duration::from_secs(20),
        );
    let mut observed_stop_during_callback = false;
    let result = run_contained_regression(&request, &mut |identity| {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, identity.pid()) };
        assert!(!handle.is_null());
        // The callback stays blocked until the cutoff stops the process. It polls instead of
        // sleeping a fixed time, because a loaded machine delays the stop by a varying amount.
        let mut code = 259;
        let mut observed = 0;
        while start.elapsed() < Duration::from_secs(15) {
            observed = unsafe { GetExitCodeProcess(handle, &mut code) };
            if observed == 0 || code != 259 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        unsafe { CloseHandle(handle) };
        observed_stop_during_callback = observed != 0 && code != 259;
        assert_ne!(observed, 0);
        assert_ne!(
            code, 259,
            "cutoff must terminate during the blocked callback"
        );
        Ok(())
    });
    assert_eq!(
        result.outcome().termination_reason(),
        Some(RegressionTerminationReason::Deadline)
    );
    assert!(
        observed_stop_during_callback,
        "callback must actually observe the stopped process"
    );
    assert!(result.duration_ms() <= 20_000);
}

#[cfg(windows)]
#[test]
fn bounded_regression_rejects_identity_scripts_and_invalid_budgets() {
    let _serial = serial();
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};
    let dir = TempDir::new().unwrap();
    let out = fs::File::create(dir.path().join("out")).unwrap();
    let err = fs::File::create(dir.path().join("err")).unwrap();
    let args = Vec::new();
    let env: Vec<_> = std::env::vars_os().collect();
    let executable = std::env::current_exe().unwrap();
    let script = dir.path().join("check.CMD");
    fs::write(&script, "@echo launched>marker").unwrap();
    for (path, digest, budget) in [
        (executable.clone(), "0".repeat(64), 2),
        (
            script.clone(),
            format!("{:x}", Sha256::digest(fs::read(&script).unwrap())),
            2,
        ),
        (
            executable.clone(),
            format!("{:x}", Sha256::digest(fs::read(&executable).unwrap())),
            301,
        ),
    ] {
        let start = Instant::now();
        let request = RegressionProcessRequest::new(dir.path(), &args, &out, &err)
            .with_program(&path, &digest)
            .with_environment(&env)
            .with_deadlines(
                start,
                start + Duration::from_secs(1),
                start + Duration::from_secs(budget),
            );
        let result =
            run_contained_regression(&request, &mut |_| panic!("invalid request launched"));
        assert!(result.outcome().is_not_started(), "{result:?}");
        assert!(result.process().is_none());
    }
    assert!(!dir.path().join("marker").exists());
}

#[cfg(unix)]
#[test]
fn test_time_unix_requires_authorization() {
    let _serial = serial();
    use std::time::{Duration, Instant};
    let dir = TempDir::new().unwrap();
    let out = fs::File::create(dir.path().join("out")).unwrap();
    let err = fs::File::create(dir.path().join("err")).unwrap();
    let args = vec!["test".into(), "--help".into()];
    let start = Instant::now();
    let request = RegressionProcessRequest::new(dir.path(), &args, &out, &err).with_deadlines(
        start,
        start + Duration::from_secs(1),
        start + Duration::from_secs(2),
    );
    let result =
        run_contained_regression(&request, &mut |_| panic!("unauthorized request launched"));
    assert!(result.outcome().is_not_started());
    assert!(result.process().is_none());
}

#[cfg(unix)]
#[test]
fn test_time_unix_normal_exit_and_deadline() {
    let (result, dir, _) = bounded_regression_case("descendant", 4000, 6000, false, 0);
    assert!(dir.path().join("marker").is_file());
    assert_eq!(result.outcome().exit_code(), Some(Some(0)), "{result:?}");
    let grandchild: libc::pid_t = fs::read_to_string(dir.path().join("marker"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(grandchild, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    println!("grandchild_pid={grandchild} liveness=absent");
    let mut unrelated = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "bounded_regression_fixture", "--ignored"])
        .env("GAL_BOUNDED_FIXTURE_MODE", "sleep")
        .env("GAL_BOUNDED_FIXTURE_MARKER", dir.path().join("unrelated"))
        .spawn()
        .unwrap();
    let (result, _, _) = bounded_regression_case("sleep", 500, 3000, false, 0);
    assert_eq!(
        result.outcome().termination_reason(),
        Some(RegressionTerminationReason::Deadline),
        "{result:?}"
    );
    assert!(unrelated.try_wait().unwrap().is_none());
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn test_time_unix_cancellation_stops_during_callback() {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let dir = TempDir::new().unwrap();
    let exe = std::env::current_exe().unwrap();
    let digest = format!("{:x}", Sha256::digest(fs::read(&exe).unwrap()));
    let out = fs::File::create(dir.path().join("out")).unwrap();
    let err = fs::File::create(dir.path().join("err")).unwrap();
    let args = vec![
        "--exact".into(),
        "bounded_regression_fixture".into(),
        "--ignored".into(),
    ];
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| k != "GAL_BOUNDED_FIXTURE_MODE" && k != "GAL_BOUNDED_FIXTURE_MARKER")
        .collect();
    env.push(("GAL_BOUNDED_FIXTURE_MODE".into(), "sleep".into()));
    env.push((
        "GAL_BOUNDED_FIXTURE_MARKER".into(),
        dir.path().join("marker").into_os_string(),
    ));
    let cancel = AtomicBool::new(false);
    let start = Instant::now();
    let request = RegressionProcessRequest::new(dir.path(), &args, &out, &err)
        .with_program(&exe, &digest)
        .with_environment(&env)
        .with_deadlines(
            start,
            start + Duration::from_secs(4),
            start + Duration::from_secs(6),
        )
        .with_cancellation(&cancel);
    let mut stopped = false;
    let result = run_contained_regression(&request, &mut |identity| {
        let until = Instant::now() + Duration::from_secs(2);
        while !dir.path().join("marker").exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(dir.path().join("marker").exists());
        cancel.store(true, Ordering::Release);
        while Instant::now() < until {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    identity.pid(),
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            assert_eq!(rc, 0);
            if unsafe { info.si_pid() } != 0 {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stopped);
        Ok(())
    });
    assert!(stopped);
    assert_eq!(
        result.outcome().termination_reason(),
        Some(RegressionTerminationReason::Cancelled),
        "{result:?}"
    );
}
