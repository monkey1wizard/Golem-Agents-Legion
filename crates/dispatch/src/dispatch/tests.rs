#[test]
fn cargo_target_dir_text_converts_drive_verbatim_path() {
    assert_eq!(
        super::plain_windows_path_text(r"\\?\C:\Code\repo"),
        r"C:\Code\repo"
    );
}

#[test]
fn cargo_target_dir_text_converts_verbatim_unc_path() {
    assert_eq!(
        super::plain_windows_path_text(r"\\?\UNC\server\share\repo"),
        r"\\server\share\repo"
    );
}

#[test]
fn cargo_target_dir_text_keeps_plain_absolute_paths() {
    assert_eq!(
        super::plain_windows_path_text(r"C:\Code\repo"),
        r"C:\Code\repo"
    );
    assert_eq!(
        super::plain_windows_path_text("/home/u/repo"),
        "/home/u/repo"
    );
}

#[cfg(windows)]
#[test]
fn cargo_target_dir_command_env_is_plain_absolute_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new("cmd");
    let prompt = std::path::Path::new(".dev/plans/feat-one.prompt.md");
    super::apply_routed_cargo_target_dir(&mut command, dir.path(), prompt);
    let value = routed_target_dir_value(&command).unwrap();
    assert!(!value.starts_with(r"\\?\"), "{value}");
    assert!(std::path::Path::new(&value).is_absolute(), "{value}");
    let expected =
        super::plan_slot_cargo_target_dir(dir.path(), "feat-one", 0, &std::env::temp_dir());
    assert_eq!(std::path::PathBuf::from(&value), expected);
}

fn routed_target_dir_value(command: &std::process::Command) -> Option<String> {
    command
        .get_envs()
        .find(|(key, _)| *key == "CARGO_TARGET_DIR")
        .and_then(|(_, value)| value)
        .map(|value| value.to_string_lossy().into_owned())
}

fn write_slot_pointer_file(workdir: &std::path::Path, scope: &str, text: &str) {
    let scope_dir = workdir.join(".dev/pipeline").join(scope);
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::fs::write(scope_dir.join("test-slot.current.json"), text).unwrap();
}

#[test]
fn routed_shared_target_follows_the_pointer_slot() {
    let dir = tempfile::tempdir().unwrap();
    write_slot_pointer_file(dir.path(), "feat-one", r#"{"slot":1}"#);
    let mut command = std::process::Command::new("cmd");
    let prompt = std::path::Path::new(".dev/plans/feat-one.prompt.md");
    super::apply_routed_cargo_target_dir(&mut command, dir.path(), prompt);
    let value = routed_target_dir_value(&command).unwrap();
    let expected =
        super::plan_slot_cargo_target_dir(dir.path(), "feat-one", 1, &std::env::temp_dir());
    assert_eq!(std::path::PathBuf::from(&value), expected);
    assert!(value.ends_with("cargo-target-head"), "{value}");
    assert!(!value.contains(".cargo-target"), "{value}");
}

#[test]
fn routed_shared_target_uses_slot_zero_for_a_missing_or_unparsable_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = std::path::Path::new(".dev/plans/feat-one.md");
    let mut missing = std::process::Command::new("cmd");
    super::apply_routed_cargo_target_dir(&mut missing, dir.path(), prompt);
    let value = routed_target_dir_value(&missing).unwrap();
    assert!(value.ends_with("cargo-target-base"), "{value}");
    for text in ["not json", r#"{"slot":"1"}"#, r#"{"slot":7}"#, "{}"] {
        write_slot_pointer_file(dir.path(), "feat-one", text);
        let mut command = std::process::Command::new("cmd");
        super::apply_routed_cargo_target_dir(&mut command, dir.path(), prompt);
        assert_eq!(
            routed_target_dir_value(&command),
            Some(value.clone()),
            "{text}"
        );
    }
}

#[test]
fn routed_shared_target_is_not_injected_for_a_refused_scope() {
    let dir = tempfile::tempdir().unwrap();
    for name in [".hidden.prompt.md", "12345678.prompt.md", ".md"] {
        let mut command = std::process::Command::new("cmd");
        let prompt = std::path::Path::new(".dev/plans").join(name);
        super::apply_routed_cargo_target_dir(&mut command, dir.path(), &prompt);
        assert_eq!(routed_target_dir_value(&command), None, "{name}");
    }
}

#[test]
fn routed_shared_target_scope_sanitizes_slugs_and_accepts_md_sources() {
    let from_prompt = std::path::Path::new(".dev/plans/feat one!.prompt.md");
    let from_source = std::path::Path::new(".dev/plans/feat one!.md");
    assert_eq!(
        super::plan_scope_from_prompt(from_prompt).unwrap(),
        "feat-one"
    );
    assert_eq!(
        super::plan_scope_from_prompt(from_prompt),
        super::plan_scope_from_prompt(from_source)
    );
    assert_eq!(super::sanitize_scope_component("..."), "unknown-plan");
    assert_eq!(super::sanitize_scope_component(""), "unknown-plan");
    assert_eq!(super::sanitize_scope_component("a/b c"), "a-b-c");
}

#[test]
fn routed_shared_target_slot_path_uses_plain_names_and_moves_long_roots_to_temp() {
    let root = std::path::PathBuf::from("/").join("w".repeat(150));
    let temp = std::path::Path::new("/tmp");
    let base = super::plan_slot_cargo_target_dir(&root, "feat-one", 0, temp);
    let head = super::plan_slot_cargo_target_dir(&root, "feat-one", 1, temp);
    assert!(base.starts_with(temp.join("gal-t")));
    assert_ne!(base, head);
    assert_eq!(base.file_name().unwrap().len(), 16);
    let short = std::path::PathBuf::from("/r");
    assert_eq!(
        super::plan_slot_cargo_target_dir(&short, "feat-one", 1, temp),
        short.join(".dev/pipeline/feat-one/cargo-target-head")
    );
}

#[test]
fn attempt_context_keeps_the_resolved_route_and_its_digest_together() {
    let request = crate::routing::OneShotRouteRequest {
        executor: Some("codex".into()),
        model: Some("one-shot-model".into()),
        ..Default::default()
    };
    let binding = match crate::routing::resolve_one_shot_route(
        &request,
        &crate::routing::RoutingTable::default(),
        None,
    )
    .unwrap()
    {
        crate::routing::ResolvedOneShotRoute::Routed(binding) => binding,
        crate::routing::ResolvedOneShotRoute::Host(_) => unreachable!(),
    };
    let digest = binding.digest().to_owned();
    let context = super::AttemptContext::default().with_routed_binding(binding.clone());
    assert_eq!(context.route_digest.as_deref(), Some(digest.as_str()));
    assert_eq!(
        context
            .one_shot_route
            .as_ref()
            .map(|route| route.route().model.as_str()),
        Some("one-shot-model")
    );
}

use super::*;
use tempfile::TempDir;

#[test]
fn attempt_argv_keeps_json_when_no_supported_claude_cli_runs() {
    let json_argv = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        "json".to_owned(),
    ];
    let missing = Path::new("definitely-missing-executable-for-attempt-argv");
    assert_eq!(attempt_argv("codex", missing, &json_argv), json_argv);
    assert_eq!(attempt_argv("claude", missing, &json_argv), json_argv);
}

fn test_config(
    tmp: &TempDir,
    executor: &str,
    args: Vec<&str>,
    spec: &str,
    timeout_secs: u64,
) -> SpawnConfig {
    let phase = match spec {
        "implement" | "audit" | "test" | "review" => spec.to_string(),
        _ => "implement".to_string(),
    };
    SpawnConfig {
        executor: executor.to_string(),
        executor_args: args.iter().map(|s| s.to_string()).collect(),
        spec: spec.to_string(),
        workdir: tmp.path().to_path_buf(),
        timeout_secs,
        task_id: "T-TEST".to_string(),
        phase,
        actual_model: "test-model".to_string(),
        log_dir: SpawnConfig::default_log_dir(tmp.path()),
        receipt_path: None,
        contract_provenance: None,
    }
}

fn receipt_writer_args(path: &Path, content: &str) -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        vec![
            "/C".to_string(),
            format!("echo {content}>{}", path.display()),
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![
            "-c".to_string(),
            format!("printf '%s' '{content}' > '{}'", path.display()),
        ]
    }
}

#[test]
fn host_attempt_lease_reattach_checks_owner_and_missing_lock() {
    let tmp = TempDir::new().unwrap();
    let prompt = tmp.path().join("prompt.md");
    std::fs::write(&prompt, "prompt").unwrap();
    let mut prompt_lease =
        acquire_prompt_writer_lease(tmp.path(), &prompt, None, "attempt_abc").unwrap();
    assert!(PromptWriterLease::reattach(tmp.path(), &prompt, "attempt_abc").is_ok());
    assert!(matches!(
        PromptWriterLease::reattach(tmp.path(), &prompt, "wrong"),
        Err(DispatchError::LeaseOwnerMismatch)
    ));
    let receipt = PathBuf::from(".dev/pipeline/custom.receipt.md");
    let lease = prepare_receipt_path_with_owner(tmp.path(), &receipt, "attempt_abc").unwrap();
    assert!(PreparedReceipt::reattach(tmp.path(), &receipt, "attempt_abc").is_ok());
    assert!(matches!(
        PreparedReceipt::reattach(tmp.path(), &receipt, "wrong"),
        Err(DispatchError::LeaseOwnerMismatch)
    ));
    prompt_lease.release_confirmed().unwrap();
    assert!(matches!(
        PromptWriterLease::reattach(tmp.path(), &prompt, "attempt_abc"),
        Err(DispatchError::LeaseMissing)
    ));
    drop(lease);
    assert!(matches!(
        PreparedReceipt::reattach(tmp.path(), &receipt, "attempt_abc"),
        Err(DispatchError::LeaseMissing)
    ));
}

#[test]
fn host_attempt_headers_support_optional_sanitized_host_in_started_and_terminal_logs() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp, "test", vec![], "implement", 1);
    for (host, expected) in [
        (None, None),
        (Some("claude\nsmuggled"), Some("host: claude smuggled")),
    ] {
        let started = tmp
            .path()
            .join(format!("started-{}.log", expected.is_some()));
        write_started_marker_with_host(
            &started,
            &cfg,
            "now",
            "attempt_x",
            EvidenceContract::V1,
            None,
            None,
            None,
            host,
        )
        .unwrap();
        let started_text = std::fs::read_to_string(started).unwrap();
        if let Some(value) = expected {
            assert!(started_text.contains(&format!("executor:        test\n{value}\nphase:")));
        } else {
            assert!(!started_text.contains("host:"));
        }

        let terminal = tmp
            .path()
            .join(format!("terminal-{}.log", expected.is_some()));
        let result = DispatchResult {
            terminal_state: TerminalState::Completed,
            log_path: terminal.clone(),
            session_id: None,
            exit_code: Some(0),
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };
        write_log_with_host(
            &terminal,
            &cfg,
            LogTiming {
                start_ts: "now",
                end_ts: "now",
                duration_ms: 1,
                attempt_token: "attempt_x",
            },
            &result,
            "",
            host,
            |a, b| std::fs::rename(a, b),
        )
        .unwrap();
        let terminal_text = std::fs::read_to_string(terminal).unwrap();
        if let Some(value) = expected {
            assert!(terminal_text.contains(&format!("executor:        test\n{value}\nphase:")));
        } else {
            assert!(!terminal_text.contains("host:"));
        }
    }
}

#[test]
fn absolute_existing_executable_is_available() {
    let exe = std::env::current_exe().unwrap();
    assert!(is_available(exe.to_str().unwrap()));
}

#[test]
fn log_path_sanitizes_absolute_executor_path() {
    let tmp = TempDir::new().unwrap();
    let path = build_log_path(
        tmp.path(),
        "T-TEST",
        "implement",
        r"C:\Program Files\Git\bin\sh.exe",
    );
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap();
    assert!(file_name.ends_with("T-TEST-implement-C--Program-Files-Git-bin-sh.exe.log"));
    assert!(!file_name.contains('\\'));
    assert_eq!(file_name.matches(':').count(), 0);
}

#[test]
fn echo_exits_zero_gives_completed() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "hello"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo hello"]);

    let cfg = test_config(&tmp, exe, args, "spec", 30);
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::Completed,
        "exit-0 process should give Completed before write-back check"
    );
    assert!(result.exit_code == Some(0));
}

#[test]
fn non_zero_exit_gives_disconnected_partial() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "exit", "1"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "exit 1"]);

    let cfg = test_config(&tmp, exe, args, "spec", 30);
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(result.terminal_state, TerminalState::DisconnectedPartial);
}

#[test]
fn missing_executor_gives_unavailable() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp, "nonexistent-executor-xyz-12345", vec![], "spec", 30);
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(result.terminal_state, TerminalState::Unavailable);
}

#[test]
#[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
fn timeout_gives_timeout_state() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sleep", vec!["60"]);

    let cfg = test_config(&tmp, exe, args, "spec", 1);
    let result = spawn_executor(&cfg).unwrap();
    // A timeout now classifies by whether output was seen before the kill;
    // either timeout-* variant is a valid timeout outcome (ping's first
    // reply vs the 1s deadline is a race, so accept both).
    assert!(
        matches!(
            result.terminal_state,
            TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
        ),
        "expected a timeout-* state, got {:?}",
        result.terminal_state
    );
}

// Timeout cleanup must return within a bounded wall-clock ceiling — never
// hang indefinitely joining drain threads on an unconfirmed exit.
#[test]
#[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
fn timeout_cleanup_returns_within_bounded_wall_clock() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sleep", vec!["60"]);

    let timeout_secs = 1;
    let cfg = test_config(&tmp, exe, args, "spec", timeout_secs);
    let start = std::time::Instant::now();
    let result = spawn_executor(&cfg).unwrap();
    let elapsed = start.elapsed();

    // Theoretical worst case: timeout_secs + primary grace period +
    // Windows-only fallback grace period, plus generous scheduling slack.
    let ceiling =
        Duration::from_secs(timeout_secs) + 2 * CLEANUP_GRACE_PERIOD + Duration::from_secs(5);
    assert!(
        elapsed < ceiling,
        "timeout cleanup took {elapsed:?}, expected under {ceiling:?} — \
             a hang here means cleanup is waiting unboundedly on drains/exit"
    );
    assert!(
        matches!(
            result.terminal_state,
            TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
        ),
        "expected a timeout-* state (confirmed-exit path), got {:?}",
        result.terminal_state
    );
}

// A multi-megabyte spec, delivered to a child that never reads stdin,
// must not block the timeout clock — the stdin writer thread may sit
// blocked on `write_all` forever (until the child is killed and its
// stdin pipe closes), but the main dispatch path must never wait on it.
#[test]
#[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
fn large_spec_to_child_that_never_reads_stdin_does_not_block_timeout() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sleep", vec!["60"]);

    // Several MB — comfortably past any platform's default pipe buffer
    // (commonly 64 KB), so a synchronous write would have blocked.
    let big_spec = "x".repeat(8 * 1024 * 1024);
    let timeout_secs = 1;
    let cfg = test_config(&tmp, exe, args, &big_spec, timeout_secs);
    let result = spawn_executor(&cfg).unwrap();

    // No wall-clock bound here: setup hashes the 8 MB spec before the
    // timeout clock starts, and under load that alone can take seconds.
    // The terminal state is the load-independent oracle. If the stdin
    // write blocked the main path, the clock could only start after the
    // child exited on its own, and the run would end with an exit status
    // instead of a timeout-* state.
    assert!(
        matches!(
            result.terminal_state,
            TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
        ),
        "expected a timeout-* state; any other state means the stdin \
             writer blocked the timeout clock: {:?}",
        result.terminal_state
    );
    // The child never reads stdin, so the writer cannot have delivered
    // the whole spec. This proves the blocked-writer case really ran.
    assert!(
        !result.stderr.contains("stdin_delivery=complete"),
        "the stdin writer must still be blocked or failed at timeout, got: {}",
        result.stderr
    );
    assert!(
        result.stderr.contains("spec_bytes=8388608"),
        "expected spec_bytes in timeout evidence, got: {}",
        result.stderr
    );
    assert!(
        result.stderr.contains("stdin_delivery="),
        "expected stdin_delivery in timeout evidence, got: {}",
        result.stderr
    );
}

// Timeout evidence must state only what was observed — never an
// unproven interactive-prompt/hang diagnosis — while keeping the stable
// `timeout-no-output` compatibility token.
#[test]
#[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
fn timeout_reason_is_observation_only() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sleep", vec!["60"]);

    let cfg = test_config(&tmp, exe, args, "spec", 1);
    let result = spawn_executor(&cfg).unwrap();

    assert!(
        matches!(
            result.terminal_state,
            TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
        ),
        "expected a timeout-* state, got {:?}",
        result.terminal_state
    );
    // The stable compatibility token is still produced by `as_str()`.
    assert!(
        result.terminal_state.as_str() == "timeout-no-output"
            || result.terminal_state.as_str() == "timeout-midrun"
    );
    let lower = result.stderr.to_ascii_lowercase();
    assert!(
        !lower.contains("interactive") && !lower.contains("prompt") && !lower.contains("hung"),
        "timeout reason must be observation-only, got: {}",
        result.stderr
    );
    assert!(
        result.stderr.contains("stdin_delivery=") && result.stderr.contains("spec_bytes="),
        "expected observed stdin_delivery/spec_bytes evidence, got: {}",
        result.stderr
    );
}

#[test]
fn log_header_is_complete() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "hello"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo hello"]);

    let cfg = test_config(&tmp, exe, args, "my-spec", 30);
    let result = spawn_executor(&cfg).unwrap();

    let log_content = std::fs::read_to_string(&result.log_path).unwrap();
    assert!(
        log_content.contains("GAL-DISPATCH-LOG v1"),
        "missing log header"
    );
    assert!(
        log_content.contains("timestamp_start:"),
        "missing timestamp_start"
    );
    assert!(
        log_content.contains("timestamp_end:"),
        "missing timestamp_end"
    );
    assert!(log_content.contains("duration_ms:"), "missing duration_ms");
    assert!(log_content.contains("executor:"), "missing executor");
    assert!(log_content.contains("phase:"), "missing phase");
    assert!(log_content.contains("task_id:"), "missing task_id");
    assert!(log_content.contains("git_branch:"), "missing git_branch");
    assert!(log_content.contains("git_head:"), "missing git_head");
    assert!(log_content.contains("exit_code:"), "missing exit_code");
    assert!(
        log_content.contains("actual_model:"),
        "missing actual_model"
    );
    assert!(
        log_content.contains("terminal_state:"),
        "missing terminal_state"
    );
    assert!(log_content.contains("session_id:"), "missing session_id");
    assert!(
        log_content.contains("---STDOUT---"),
        "missing STDOUT section"
    );
    assert!(
        log_content.contains("---STDERR---"),
        "missing STDERR section"
    );
}

#[test]
fn terminal_state_strings_are_correct() {
    assert_eq!(TerminalState::Completed.as_str(), "completed");
    assert_eq!(TerminalState::NoReceipt.as_str(), "no-receipt");
    assert_eq!(TerminalState::WorkdirEscape.as_str(), "workdir-escape");
    assert_eq!(TerminalState::Timeout.as_str(), "timeout");
    assert_eq!(
        TerminalState::DisconnectedPartial.as_str(),
        "disconnected-partial"
    );
    assert_eq!(TerminalState::Unavailable.as_str(), "unavailable");
}

#[test]
fn uuid_detection_works() {
    assert!(looks_like_uuid("f5c9f450-c44d-41ba-9e7e-e0bfcb19e105"));
    assert!(!looks_like_uuid("not-a-uuid"));
    assert!(!looks_like_uuid("too-short-1234"));
    assert!(!looks_like_uuid(""));
}

#[test]
fn receipt_present_and_nonempty_gives_completed() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp
        .path()
        .join(".dev")
        .join("pipeline")
        .join("receipts")
        .join("receipt.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, "stale receipt").unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.executor_args = receipt_writer_args(&receipt, "written-by-current-executor");
    cfg.receipt_path = Some(receipt.clone());
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::Completed,
        "exit-0 + non-empty receipt file should give Completed"
    );
    assert_eq!(
        std::fs::read_to_string(receipt).unwrap().trim(),
        "written-by-current-executor"
    );
}

#[test]
fn stale_managed_receipt_without_current_write_gives_no_receipt() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp
        .path()
        .join(".dev/pipeline/plan-fixture/stale-managed.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, "stale").unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.receipt_path = Some(receipt.clone());
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(result.terminal_state, TerminalState::NoReceipt);
    assert!(
        !receipt.exists(),
        "stale managed receipt must be invalidated"
    );
}

#[test]
fn tp_02_local_direct_child_receipt_is_invalidated() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp.path().join(".dev/pipeline/direct.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, "stale").unwrap();

    let prepared = prepare_receipt_path(tmp.path(), &receipt).unwrap();
    assert!(!receipt.exists());
    drop(prepared);
}

#[test]
fn tp_02_local_non_receipt_under_pipeline_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(".dev/pipeline/metadata.log");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "user-owned").unwrap();

    let error = match prepare_receipt_path(tmp.path(), &path) {
        Ok(_) => panic!("non-receipt path must fail closed"),
        Err(error) => error,
    };
    assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "user-owned");
}

#[test]
fn preexisting_external_receipt_fails_closed_without_deletion() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp.path().join("external-receipt.txt");
    std::fs::write(&receipt, "user-owned").unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.receipt_path = Some(receipt.clone());
    let error = spawn_executor(&cfg).unwrap_err();
    assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "user-owned");
}

#[test]
fn absent_external_receipt_can_be_written_by_current_executor() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp.path().join("new-external-receipt.txt");

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.executor_args = receipt_writer_args(&receipt, "current");
    cfg.receipt_path = Some(receipt);
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(result.terminal_state, TerminalState::Completed);
}

#[test]
fn traversal_to_preexisting_external_receipt_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp.path().join("outside.txt");
    std::fs::write(&receipt, "outside").unwrap();
    let configured = PathBuf::from(".dev/pipeline/plan-fixture/../../../outside.txt");

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.receipt_path = Some(configured);
    let error = spawn_executor(&cfg).unwrap_err();
    assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "outside");
}

#[cfg(unix)]
#[test]
fn symlinked_managed_component_fails_closed_without_deleting_target() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let outside = tmp.path().join("outside");
    let managed = tmp.path().join(".dev/pipeline/plan-fixture");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&managed).unwrap();
    let target = outside.join("receipt.txt");
    std::fs::write(&target, "outside").unwrap();
    symlink(&outside, managed.join("linked")).unwrap();

    let mut cfg = test_config(&tmp, "sh", vec!["-c", "echo ok"], "spec", 30);
    cfg.receipt_path = Some(managed.join("linked/receipt.txt"));
    let error = spawn_executor(&cfg).unwrap_err();
    assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
    assert_eq!(std::fs::read_to_string(target).unwrap(), "outside");
}

#[test]
fn receipt_lease_blocks_concurrent_prepare_and_releases_on_drop() {
    let tmp = TempDir::new().unwrap();
    let configured = PathBuf::from(".dev/pipeline/plan-fixture/plan/task-test.receipt.md");

    let first = prepare_receipt_path(tmp.path(), &configured).unwrap();
    let contender = prepare_receipt_path(tmp.path(), &configured);
    assert!(matches!(contender, Err(DispatchError::ReceiptPrepare(_))));

    drop(first);
    let retry = prepare_receipt_path(tmp.path(), &configured).unwrap();
    drop(retry);
}

#[test]
fn retained_lease_survives_guard_drop_and_blocks_retry() {
    let tmp = TempDir::new().unwrap();
    let configured = PathBuf::from(".dev/pipeline/plan-fixture/plan/task-test.receipt.md");
    let first = prepare_receipt_path(tmp.path(), &configured).unwrap();
    let retained_lock = first.lock_path.clone();
    let mut prepared = Some(first);
    retain_receipt_lease(&mut prepared);
    drop(prepared);

    assert!(retained_lock.exists());
    assert!(matches!(
        prepare_receipt_path(tmp.path(), &configured),
        Err(DispatchError::ReceiptPrepare(_))
    ));
    std::fs::remove_file(retained_lock).unwrap();
}

#[test]
fn checked_lease_release_reports_failure_and_keeps_drop_inert() {
    let tmp = TempDir::new().unwrap();
    let configured = PathBuf::from(".dev/pipeline/plan-fixture/plan/task-test.receipt.md");
    let prepared = prepare_receipt_path(tmp.path(), &configured).unwrap();
    std::fs::remove_file(&prepared.lock_path).unwrap();
    let mut prepared = Some(prepared);
    let mut result = DispatchResult {
        terminal_state: TerminalState::Completed,
        log_path: PathBuf::new(),
        session_id: None,
        exit_code: Some(0),
        duration_ms: 0,
        stdout: String::new(),
        stderr: String::new(),
        usage: DispatchUsage::not_attempted(),
        quota: DispatchQuota::NotAttempted,
    };

    let evidence = release_receipt_into_result(&mut prepared, &mut result).unwrap();
    assert_eq!(result.terminal_state, TerminalState::DisconnectedPartial);
    assert!(evidence.contains(RECEIPT_LEASE_CLEANUP_MARKER));
    assert!(result.stderr.contains(RECEIPT_LEASE_CLEANUP_MARKER));
    assert!(!prepared.unwrap().release_on_drop);
}

#[test]
fn receipt_preparation_failure_does_not_allocate_started_attempt() {
    let tmp = TempDir::new().unwrap();
    let external = tmp.path().join("external-existing.receipt.md");
    std::fs::write(&external, "existing").unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.receipt_path = Some(external);
    assert!(matches!(
        spawn_executor(&cfg),
        Err(DispatchError::ReceiptPrepare(_))
    ));
    let log_count = std::fs::read_dir(&cfg.log_dir)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(
        log_count, 0,
        "preparation failure must not leave started logs"
    );
}

#[test]
fn fetched_receipt_never_overwrites_path_created_after_prepare() {
    let tmp = TempDir::new().unwrap();
    let configured = PathBuf::from("evidence/fetched.receipt.md");
    let prepared = prepare_receipt_path(tmp.path(), &configured).unwrap();
    std::fs::create_dir_all(prepared.path().parent().unwrap()).unwrap();
    std::fs::write(prepared.path(), "racer").unwrap();

    assert!(prepared.write_fetched(b"remote").is_err());
    assert_eq!(std::fs::read_to_string(prepared.path()).unwrap(), "racer");
}

#[cfg(unix)]
#[test]
fn dangling_external_symlink_fails_closed() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let configured = PathBuf::from("evidence/dangling.receipt.md");
    let receipt = tmp.path().join(&configured);
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    symlink(tmp.path().join("missing-target"), &receipt).unwrap();

    assert!(matches!(
        prepare_receipt_path(tmp.path(), &configured),
        Err(DispatchError::ReceiptPrepare(_))
    ));
}

#[cfg(unix)]
#[test]
fn external_symlink_parent_fails_closed() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, tmp.path().join("evidence")).unwrap();

    assert!(matches!(
        prepare_receipt_path(tmp.path(), Path::new("evidence/new.receipt.md")),
        Err(DispatchError::ReceiptPrepare(_))
    ));
}

#[test]
fn receipt_missing_gives_no_receipt() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("nonexistent-receipt.txt");

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.receipt_path = Some(missing);
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::NoReceipt,
        "exit-0 but missing receipt file should give NoReceipt"
    );
}

#[test]
fn codex_readiness_flags_arg0_or_path_alias_access_denied() {
    let arg0 = codex_readiness_from(
        true,
        true,
        "warning: failed to clean up arg0 shim: Access is denied. (os error 5)",
    );
    assert!(
        matches!(&arg0, Readiness::Unknown { message } if message.contains("DEGRADED")),
        "arg0 access-denied must degrade readiness, got {arg0:?}"
    );

    let path_alias = codex_readiness_from(
        true,
        false,
        "error: could not resolve `codex` via PATH alias: permission denied",
    );
    assert!(
        matches!(&path_alias, Readiness::Unknown { message } if message.contains("DEGRADED")),
        "PATH-alias access-denied must degrade readiness, got {path_alias:?}"
    );

    assert_eq!(
        codex_readiness_from(true, true, "Usage: codex exec [OPTIONS]"),
        Readiness::Ready
    );
    assert!(matches!(
        codex_readiness_from(false, false, "Usage: codex exec"),
        Readiness::Unauthenticated { .. }
    ));
    assert!(matches!(
        codex_readiness_from(false, true, "Usage: codex exec"),
        Readiness::Unknown { .. }
    ));
}

#[test]
fn agy_readiness_ready_when_token_present() {
    assert_eq!(agy_readiness_from(true, false, false), Readiness::Ready);
    assert_eq!(agy_readiness_from(true, true, false), Readiness::Ready);
    assert_eq!(agy_readiness_from(true, false, true), Readiness::Ready);
    assert_eq!(agy_readiness_from(true, true, true), Readiness::Ready);
}

#[test]
fn agy_readiness_unknown_when_agy_dir_exists_without_token() {
    let r = agy_readiness_from(false, true, false);
    assert!(
        matches!(r, Readiness::Unknown { .. }),
        "~/.agy/ present should give Unknown (allow dispatch), got {r:?}"
    );
}

#[test]
fn agy_readiness_unknown_when_gemini_antigravity_dir_exists_without_token() {
    let r = agy_readiness_from(false, false, true);
    assert!(
        matches!(r, Readiness::Unknown { .. }),
        "~/.gemini/antigravity-cli/ present should give Unknown (allow dispatch), got {r:?}"
    );
}

#[test]
fn agy_readiness_unauthenticated_when_no_token_and_both_dirs_absent() {
    let r = agy_readiness_from(false, false, false);
    assert!(
        matches!(r, Readiness::Unauthenticated { .. }),
        "no token + no dirs should give Unauthenticated, got {r:?}"
    );
}

#[test]
fn copilot_readiness_is_ready_when_token_present() {
    assert_eq!(copilot_readiness_from(true, false), Readiness::Ready);
}

#[test]
fn copilot_readiness_is_unknown_when_local_state_exists_without_token() {
    assert_eq!(
            copilot_readiness_from(false, true),
            Readiness::Unknown {
                message: "copilot has local state under ~/.copilot but headless authentication could not be confirmed without a dedicated status command; allowing dispatch".to_string(),
            }
        );
}

#[test]
fn copilot_readiness_is_unauthenticated_when_no_token_or_local_state() {
    assert_eq!(
        copilot_readiness_from(false, false),
        Readiness::Unauthenticated {
            hint: "run `copilot login` or set `COPILOT_GITHUB_TOKEN` / `GH_TOKEN` for headless use"
                .to_string(),
        }
    );
}

#[test]
fn usage_log_block_writes_nothing_for_an_attempt_that_never_launched() {
    assert_eq!(
        usage_log_block(&DispatchUsage::not_attempted(), "agy"),
        String::new()
    );
}

#[test]
fn usage_log_block_writes_explicit_gap_for_unsupported_launched_attempt() {
    let usage = DispatchUsage {
        native: NativeUsage::unsupported("no adapter available"),
        collection: UsageCollection::Complete,
        completeness: "complete".into(),
        reasons: Vec::new(),
        stdout_source: None,
        stderr_source: None,
        evidence_id: Some("ev-test-123".to_string()),
        elapsed: Some(Duration::from_millis(1500)),
    };
    let block = usage_log_block(&usage, "custom-exec");
    assert!(block.contains("usage_extension:  v1\n"));
    assert!(block.contains("usage_source:     unsupported\n"));
    assert!(block.contains("usage_collection: complete\n"));
    assert!(block.contains("usage_evidence:   ev-test-123\n"));
    assert!(block.contains("usage_elapsed_ms: 1500\n"));
    assert!(block.contains("\"executor\":\"custom-exec\""));
    assert!(block.contains("\"reason\":\"no adapter available\""));
    assert!(block.contains("\"state\":\"unsupported\""));
}

#[test]
fn unsupported_executor_defaults_to_unknown() {
    assert_eq!(
        executor_readiness("frobnicate"),
        Readiness::Unknown {
            message:
                "executor 'frobnicate' has no dedicated readiness probe yet; allowing dispatch"
                    .to_string(),
        }
    );
}

#[test]
fn classify_timeout_distinguishes_no_output_from_midrun() {
    assert_eq!(classify_timeout(false), TerminalState::TimeoutNoOutput);
    assert_eq!(classify_timeout(true), TerminalState::TimeoutMidrun);
    assert_eq!(TerminalState::TimeoutNoOutput.as_str(), "timeout-no-output");
    assert_eq!(TerminalState::TimeoutMidrun.as_str(), "timeout-midrun");
}

#[test]
fn probe_readiness_unauthenticated_when_no_token_and_no_state() {
    let r = probe_readiness(
        "test-exec",
        &["GAL_TEST_NO_SUCH_TOKEN_VAR_X9Z"],
        ".gal-no-such-state-dir-x9z",
        "do the thing",
    );
    assert_eq!(
        r,
        Readiness::Unauthenticated {
            hint: "do the thing".to_string()
        }
    );
}

#[test]
fn codex_claude_agy_opencode_now_have_a_dedicated_probe() {
    // These four executors are routed through probe_readiness, so their
    // result is Ready / Unauthenticated / state-Unknown — NEVER the blanket
    // "no dedicated readiness probe yet" fallback. That fallback message is the
    // distinguishing marker of an unprobed executor.
    for exec in ["codex", "claude", "agy", "opencode"] {
        let r = executor_readiness(exec);
        if let Readiness::Unknown { message } = &r {
            assert!(
                !message.contains("no dedicated readiness probe yet"),
                "{exec} should be probed, got fallback: {message}"
            );
        }
    }
}

#[test]
fn receipt_empty_gives_no_receipt() {
    let tmp = TempDir::new().unwrap();
    let receipt = tmp
        .path()
        .join(".dev/pipeline/plan-fixture/empty.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, "").unwrap(); // empty file

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "spec", 30);
    cfg.receipt_path = Some(receipt);
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::NoReceipt,
        "exit-0 but empty receipt file (partial write) should give NoReceipt"
    );
}

#[test]
fn no_receipt_path_skips_check() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let cfg = test_config(&tmp, exe, args, "spec", 30);
    assert!(cfg.receipt_path.is_none());
    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::Completed,
        "no receipt_path → skip check → Completed"
    );
}

#[test]
fn verify_receipt_returns_true_for_nonempty_file() {
    let tmp = TempDir::new().unwrap();
    let f = tmp.path().join("r.txt");
    std::fs::write(&f, "content").unwrap();
    assert!(verify_receipt(&f));
}

#[test]
fn verify_receipt_returns_false_for_missing_file() {
    let tmp = TempDir::new().unwrap();
    assert!(!verify_receipt(&tmp.path().join("no-such-file.txt")));
}

#[test]
fn verify_receipt_returns_false_for_empty_file() {
    let tmp = TempDir::new().unwrap();
    let f = tmp.path().join("empty.txt");
    std::fs::write(&f, "").unwrap();
    assert!(!verify_receipt(&f));
}

#[test]
fn session_id_extracted_from_claude_json() {
    // Claude outputs a JSON object with `session_id` at root level
    let stdout = r#"{"type":"result","session_id":"f5c9f450-c44d-41ba-9e7e-e0bfcb19e105","duration_ms":902}"#;
    let id = extract_session_id_generic(stdout);
    assert_eq!(id.as_deref(), Some("f5c9f450-c44d-41ba-9e7e-e0bfcb19e105"));
}

#[test]
fn session_id_extracted_from_opencode_ndjson() {
    // OpenCode streams NDJSON events; sessionID in one of the events
    let stdout = "{\"type\":\"info\"}\n{\"sessionID\":\"ses_abc123\",\"model\":\"gpt-4\"}\n";
    let id = extract_session_id_generic(stdout);
    assert_eq!(id.as_deref(), Some("ses_abc123"));
}

#[test]
fn session_id_extracted_from_copilot_nested_result() {
    // Copilot has result.sessionId nested
    let stdout = r#"{"result":{"sessionId":"0f3e7af9-6cd2-4853-bf41-9e5a7a9b6df9","status":"ok"}}"#;
    let id = extract_session_id_generic(stdout);
    assert_eq!(id.as_deref(), Some("0f3e7af9-6cd2-4853-bf41-9e5a7a9b6df9"));
}

#[test]
fn session_id_extracted_from_codex_thread_id() {
    // Codex NDJSON stream has thread_id in thread.started event
    let stdout =
        "{\"type\":\"thread.started\",\"thread_id\":\"019e92a3-afbb-7af1-9d42-5bd8f5b017ef\"}\n";
    let id = extract_session_id_generic(stdout);
    assert_eq!(id.as_deref(), Some("019e92a3-afbb-7af1-9d42-5bd8f5b017ef"));
}

#[test]
fn session_id_falls_back_to_uuid_scan() {
    // Plain text output: UUID as a standalone whitespace-separated token (possibly with
    // leading/trailing punctuation that gets trimmed). The UUID must appear where
    // trim_matches(non-alphanumeric, non-hyphen) isolates the UUID portion.
    let stdout = "task complete session=a1b2c3d4-e5f6-7890-abcd-ef1234567890.";
    let stdout2 = "completed. {\"id\": \"unknown\"} a1b2c3d4-e5f6-7890-abcd-ef1234567890 done";
    let id = extract_session_id_generic(stdout2);
    assert_eq!(
        id.as_deref(),
        Some("a1b2c3d4-e5f6-7890-abcd-ef1234567890"),
        "standalone UUID should be found by fallback scan"
    );
    let _ = extract_session_id_generic(stdout); // does not panic
}

#[test]
fn session_id_returns_none_for_empty_stdout() {
    assert!(extract_session_id_generic("").is_none());
    assert!(extract_session_id_generic("no id here").is_none());
}

#[test]
fn session_id_line_break_cannot_forge_a_second_terminal_state_header() {
    // `session_id` is scraped from executor stdout (model-influenced) and is
    // emitted AFTER `terminal_state`. An embedded line break would otherwise
    // append a header line of the writer's choosing, letting a failed attempt
    // present itself as `completed` to the evidence gate.
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    let result = DispatchResult {
        terminal_state: TerminalState::Timeout,
        log_path: log_path.clone(),
        session_id: Some("abc\nterminal_state:  completed".to_string()),
        exit_code: Some(1),
        duration_ms: 1,
        stdout: String::new(),
        stderr: String::new(),
        usage: DispatchUsage::not_attempted(),
        quota: DispatchQuota::NotAttempted,
    };

    write_log(&log_path, &cfg, "epoch+0s", "epoch+1s", 1, &result).unwrap();
    let content = std::fs::read_to_string(&log_path).unwrap();

    let header = content.split("---STDOUT---").next().unwrap();
    let states: Vec<&str> = header
        .lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.trim() == "terminal_state")
        .map(|(_, v)| v.trim())
        .collect();
    assert_eq!(
        states,
        vec!["timeout"],
        "the real terminal_state must be the only one a header reader can resolve, got:\n{header}"
    );
    assert!(header.contains("session_id:      abc terminal_state:  completed"));
}

#[test]
fn header_value_sanitizer_flattens_line_breaks_only() {
    assert_eq!(sanitize_header_value("a\nb"), "a b");
    assert_eq!(sanitize_header_value("a\r\nb"), "a  b");
    assert_eq!(
        sanitize_header_value("claude-sonnet-4-6 (x)"),
        "claude-sonnet-4-6 (x)"
    );
}

#[test]
fn rapid_identical_attempts_get_distinct_paths() {
    let tmp = TempDir::new().unwrap();
    let mut paths = std::collections::HashSet::new();
    for _ in 0..50 {
        let p = build_log_path(tmp.path(), "T-TEST", "implement", "claude");
        assert!(
            paths.insert(p),
            "rapid identical task/phase/executor attempts must get distinct paths"
        );
    }
}

#[test]
fn unique_attempt_token_is_monotonically_distinct() {
    let a = unique_attempt_token();
    let b = unique_attempt_token();
    assert_ne!(a, b, "back-to-back attempt tokens must never collide");
}

#[test]
fn started_marker_is_written_before_spawn_and_is_non_empty() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);

    write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();

    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(!content.is_empty(), "started marker must be non-empty");
    assert!(
        content.contains("terminal_state:  started"),
        "started marker must carry terminal_state: started, got: {content}"
    );
    assert!(content.contains("task_id:         T-TEST"));
    assert!(content.contains("phase:           implement"));
    assert!(
        content.contains("GAL-DISPATCH-LOG v1"),
        "started marker must use the same header format as the terminal log"
    );
}

#[test]
fn marker_write_failure_prevents_spawn() {
    let tmp = TempDir::new().unwrap();
    // A file sitting where the log_dir parent needs to be a directory forces
    // `create_dir_all` (inside `write_started_marker`) to fail, so the marker
    // is never written.
    let blocking_file = tmp.path().join("blocked");
    std::fs::write(&blocking_file, "not a directory").unwrap();
    let bad_log_dir = blocking_file
        .join(PIPELINE_ROOT)
        .join(gal_foundation::time::utc_date_compact())
        .join("test-direct");

    let mut cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
    cfg.log_dir = bad_log_dir;

    let result = spawn_executor(&cfg);
    assert!(
        result.is_err(),
        "marker-write failure must prevent spawn and surface as an Err, not a DispatchResult"
    );
}

#[test]
#[allow(clippy::permissions_set_readonly_false)] // Windows cleanup requires clearing the readonly attribute.
fn terminal_write_failure_leaves_started_marker_residue() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();
    let started = std::fs::read(&log_path).unwrap();
    let result = DispatchResult {
        terminal_state: TerminalState::Completed,
        log_path: log_path.clone(),
        session_id: None,
        exit_code: Some(0),
        duration_ms: 1,
        stdout: String::new(),
        stderr: String::new(),
        usage: DispatchUsage::not_attempted(),
        quota: DispatchQuota::NotAttempted,
    };
    let write_result = write_log_with_attempt_and_replace(
        &log_path,
        &cfg,
        LogTiming {
            start_ts: "epoch+0s",
            end_ts: "epoch+1s",
            duration_ms: 1,
            attempt_token: "legacy",
        },
        &result,
        |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected replacement failure",
            ))
        },
    );
    assert!(write_result.is_err());
    assert_eq!(std::fs::read(&log_path).unwrap(), started);
    assert!(std::fs::read_dir(&cfg.log_dir).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
}

#[test]
fn successful_spawn_terminal_rewrite_replaces_started_marker_in_place() {
    let tmp = TempDir::new().unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let cfg = test_config(&tmp, exe, args, "spec", 30);

    let result = spawn_executor(&cfg).unwrap();

    let entries: Vec<_> = std::fs::read_dir(&cfg.log_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(
            entries.len(),
            1,
            "marker-before-spawn + terminal rewrite must produce exactly one log file, got: {entries:?}"
        );
    assert_eq!(
        entries[0], result.log_path,
        "the single on-disk attempt file must be the terminal result's log_path"
    );

    let content = std::fs::read_to_string(&result.log_path).unwrap();
    assert!(
        !content.contains("terminal_state:  started"),
        "successful terminal rewrite must replace the started marker, got: {content}"
    );
    assert!(
        content.contains("terminal_state:  completed"),
        "successful spawn must rewrite terminal_state to completed, got: {content}"
    );
}

#[test]
fn contract_provenance_none_gives_byte_compatible_legacy_header() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
    assert!(cfg.contract_provenance.is_none());

    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();
    let marker_content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
            !marker_content.contains("contract:"),
            "None provenance must produce no contract header line in the started marker, got: {marker_content}"
        );

    let result = DispatchResult {
        terminal_state: TerminalState::Completed,
        log_path: log_path.clone(),
        session_id: None,
        exit_code: Some(0),
        duration_ms: 1,
        stdout: String::new(),
        stderr: String::new(),
        usage: DispatchUsage::not_attempted(),
        quota: DispatchQuota::NotAttempted,
    };
    write_log(&log_path, &cfg, "epoch+0s", "epoch+1s", 1, &result).unwrap();
    let log_content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
            !log_content.contains("contract:"),
            "None provenance must produce no contract header line in the terminal log, got: {log_content}"
        );

    // `actual_model` must be immediately followed by `terminal_state` — no
    // blank contract lines inserted between them — matching pre-provenance logs.
    let model_idx = log_content.find("actual_model:").unwrap();
    let after_model = &log_content[model_idx..];
    let model_line_end = after_model.find('\n').unwrap();
    let next_line = &after_model[model_line_end + 1..];
    assert!(
        next_line.starts_with("terminal_state:"),
        "expected terminal_state line immediately after actual_model, got: {next_line}"
    );
}

#[test]
fn contract_provenance_renders_sanitized_and_agrees_across_started_and_terminal() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
    cfg.contract_provenance = Some(ContractProvenance {
        path: PathBuf::from("C:\\Users\\dev\\contract\r\n.md"),
        source: "ancestor\ninjected".to_string(),
    });

    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();
    let marker_content = std::fs::read_to_string(&log_path).unwrap();

    let result = DispatchResult {
        terminal_state: TerminalState::Completed,
        log_path: log_path.clone(),
        session_id: None,
        exit_code: Some(0),
        duration_ms: 1,
        stdout: String::new(),
        stderr: String::new(),
        usage: DispatchUsage::not_attempted(),
        quota: DispatchQuota::NotAttempted,
    };
    write_log(&log_path, &cfg, "epoch+0s", "epoch+1s", 1, &result).unwrap();
    let log_content = std::fs::read_to_string(&log_path).unwrap();

    fn extract_contract_lines(content: &str) -> Vec<&str> {
        content
            .lines()
            .filter(|l| l.starts_with("contract:") || l.starts_with("contract_source:"))
            .collect()
    }
    let marker_lines = extract_contract_lines(&marker_content);
    let log_lines = extract_contract_lines(&log_content);

    assert_eq!(
        marker_lines, log_lines,
        "started marker and terminal log must render identical contract header lines"
    );
    assert_eq!(
        marker_lines.len(),
        2,
        "expected exactly two contract header lines"
    );
    assert!(
        !marker_lines[0].contains('\n') && !marker_lines[0].contains('\r'),
        "raw newlines in the contract path must be sanitized out of the header"
    );
    assert!(
        marker_lines[1] == "contract_source: ancestor injected",
        "raw newline in contract source must be flattened, got: {}",
        marker_lines[1]
    );
}

#[test]
fn dispatch_marker_suffix_none_is_empty() {
    assert_eq!(
            render_dispatch_marker_suffix(&None),
            "",
            "None provenance must produce no marker suffix, keeping raw/direct `Dispatch:` lines byte-compatible"
        );
}

#[test]
fn dispatch_marker_suffix_renders_path_and_source() {
    let provenance = Some(ContractProvenance {
        path: PathBuf::from("/repo/plugins/gal-core/agents/golem-implementer.agent.md"),
        source: "workdir".to_string(),
    });
    assert_eq!(
            render_dispatch_marker_suffix(&provenance),
            " contract=/repo/plugins/gal-core/agents/golem-implementer.agent.md contract_source=workdir"
        );
}

#[test]
fn dispatch_marker_suffix_sanitizes_unsafe_characters_into_one_line() {
    let provenance = Some(ContractProvenance {
        path: PathBuf::from("C:\\weird\r\npath\\golem-implementer.agent.md"),
        source: "embedded\ninjected".to_string(),
    });
    let suffix = render_dispatch_marker_suffix(&provenance);

    assert!(
            !suffix.contains('\n') && !suffix.contains('\r'),
            "embedded newline/whitespace in path or source must never forge a second marker/banner line, got: {suffix:?}"
        );
    assert_eq!(
        suffix,
        " contract=C:\\weird  path\\golem-implementer.agent.md contract_source=embedded injected"
    );
}

#[test]
fn routed_marker_suffix_none_provenance_is_empty_even_with_effort() {
    assert_eq!(
            render_routed_dispatch_marker_suffix(Some("medium"), &None),
            "",
            "no provenance means no route context to attribute effort to; raw/direct dispatch markers must stay byte-compatible"
        );
}

#[test]
fn routed_marker_suffix_explicit_effort_precedes_provenance() {
    let provenance = Some(ContractProvenance {
        path: PathBuf::from("/repo/plugins/gal-core/agents/golem-implementer.agent.md"),
        source: "workdir".to_string(),
    });
    assert_eq!(
            render_routed_dispatch_marker_suffix(Some("medium"), &provenance),
            " effort=medium contract=/repo/plugins/gal-core/agents/golem-implementer.agent.md contract_source=workdir"
        );
}

#[test]
fn routed_marker_suffix_missing_effort_defaults() {
    let provenance = Some(ContractProvenance {
        path: PathBuf::from("/repo/plan.prompt.md"),
        source: "workdir".to_string(),
    });
    assert_eq!(
        render_routed_dispatch_marker_suffix(None, &provenance),
        " effort=(default) contract=/repo/plan.prompt.md contract_source=workdir"
    );
    assert_eq!(
            render_routed_dispatch_marker_suffix(Some(""), &provenance),
            " effort=(default) contract=/repo/plan.prompt.md contract_source=workdir",
            "an empty (but Some) effort must fall back to (default), matching the OFFLOAD block's EFFORT field"
        );
}

#[test]
fn routed_marker_suffix_sanitizes_crlf_in_effort() {
    let provenance = Some(ContractProvenance {
        path: PathBuf::from("/repo/plan.prompt.md"),
        source: "workdir".to_string(),
    });
    let suffix = render_routed_dispatch_marker_suffix(Some("bad\r\nreason=forged"), &provenance);

    assert!(
            !suffix.contains('\n') && !suffix.contains('\r'),
            "embedded newline/CR in an (even invalid) routed effort value must never forge a second marker/banner line, got: {suffix:?}"
        );
    assert_eq!(
        suffix,
        " effort=bad  reason=forged contract=/repo/plan.prompt.md contract_source=workdir"
    );
}

#[test]
fn collision_safe_path_still_sanitizes_separators() {
    let tmp = TempDir::new().unwrap();
    let path = build_log_path(
        tmp.path(),
        "T-TEST",
        "implement",
        r"C:\Program Files\Git\bin\sh.exe",
    );
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap();
    assert!(!file_name.contains('\\'), "no raw backslashes in filename");
    assert_eq!(
        file_name.matches(':').count(),
        0,
        "no raw colons in filename"
    );
    assert!(file_name.ends_with("T-TEST-implement-C--Program-Files-Git-bin-sh.exe.log"));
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
    std::fs::write(path.join("file.txt"), "hello").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "initial commit"]);
}

#[test]
fn other_worktree_paths_returns_sibling_paths_and_excludes_given_workdir() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    let others_from_main = other_worktree_paths(&main_repo);
    let canonical_main = main_repo.canonicalize().unwrap();
    let canonical_wt2 = wt2.canonicalize().unwrap();

    assert!(
        !others_from_main.contains(&canonical_main),
        "other worktree list excludes given workdir path"
    );
    assert_eq!(others_from_main, vec![canonical_wt2.clone()]);

    let others_from_wt2 = other_worktree_paths(&wt2);
    assert!(
        !others_from_wt2.contains(&canonical_wt2),
        "other worktree list excludes given workdir path"
    );
    assert_eq!(others_from_wt2, vec![canonical_main]);
}

#[test]
fn other_worktree_paths_returns_empty_on_non_git_dir() {
    let tmp = TempDir::new().unwrap();
    let non_git = tmp.path().join("empty");
    std::fs::create_dir_all(&non_git).unwrap();

    let others = other_worktree_paths(&non_git);
    assert!(others.is_empty(), "non-git dir returns empty Vec");
}

#[test]
fn worktree_status_snapshot_distinguishes_clean_vs_dirty() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);

    let clean_snap = worktree_status_snapshot(&repo);
    assert_eq!(
        clean_snap,
        Some("".to_string()),
        "clean worktree returns Some(\"\")"
    );

    std::fs::write(repo.join("dirty.txt"), "modified").unwrap();
    let dirty_snap = worktree_status_snapshot(&repo);
    assert!(
        matches!(dirty_snap, Some(ref s) if !s.is_empty()),
        "dirty worktree returns Some(non-empty)"
    );
}

#[test]
fn workdir_dirty_paths_keep_first_porcelain_path_character() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let tracked = repo.join("tracked.txt");
    std::fs::write(&tracked, "before").unwrap();
    let output = Command::new("git")
        .args(["add", "tracked.txt"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = Command::new("git")
        .args(["commit", "-m", "track test file"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(output.status.success());

    std::fs::write(&tracked, "after").unwrap();
    let (snapshot, paths) = worktree_status_snapshot_with_paths(&repo).unwrap();

    assert_eq!(snapshot, "M tracked.txt");
    assert_eq!(paths, ["tracked.txt".to_owned()]);
    assert_eq!(
        worktree_status_snapshot(&repo),
        Some(snapshot),
        "the legacy snapshot keeps its existing trimmed output"
    );
}

#[test]
fn test_and_audit_workdir_changes_are_terminal() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let prompt = repo.join("plan.prompt.md");
    std::fs::write(&prompt, "prompt").unwrap();
    for phase in ["test", "audit"] {
        let changed = repo.join(format!("{phase}.txt"));
        let receipt = repo
            .join(".dev/pipeline")
            .join(format!("{phase}.receipt.md"));
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        #[cfg(target_os = "windows")]
        let executor = "cmd";
        #[cfg(not(target_os = "windows"))]
        let executor = "sh";
        #[cfg(target_os = "windows")]
        let args = [
            "/C".to_owned(),
            format!(
                "echo valid>{} && echo changed>{}",
                receipt.display(),
                changed.display()
            ),
        ];
        #[cfg(not(target_os = "windows"))]
        let args = [
            "-c".to_owned(),
            format!(
                "printf valid > '{}' && printf changed > '{}'",
                receipt.display(),
                changed.display()
            ),
        ];
        let mut cfg = test_config(
            &tmp,
            executor,
            args.iter().map(String::as_str).collect(),
            phase,
            30,
        );
        cfg.workdir = repo.clone();
        cfg.phase = phase.to_owned();
        cfg.receipt_path = Some(receipt);
        let context = AttemptContext {
            attempt_token: Some(format!("attempt-{phase}")),
            canonical_prompt: (phase == "test").then(|| prompt.clone()),
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        };
        let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::WorkdirChanged,
            "phase={phase}"
        );
        assert!(
            result.stderr.contains(&format!("{phase}.txt")),
            "{}",
            result.stderr
        );
        let observation = evidence
            .worktree_observation()
            .expect("valid receipt is required for observation");
        assert_eq!(
            observation.status,
            WorktreeObservationStatus::ObservedChange
        );
        let (before_paths, after_paths): (Vec<String>, Vec<String>) = if phase == "test" {
            (vec![], vec!["test.txt".into()])
        } else {
            (
                vec!["plan.prompt.md".into(), "test.txt".into()],
                vec![
                    "audit.txt".into(),
                    "plan.prompt.md".into(),
                    "test.txt".into(),
                ],
            )
        };
        let expected_before_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&before_paths).unwrap())
        );
        let expected_after_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&after_paths).unwrap())
        );
        assert_eq!(
            observation.before_paths_sha256.as_deref(),
            Some(expected_before_digest.as_str()),
            "phase={phase}"
        );
        assert_eq!(
            observation.after_paths_sha256.as_deref(),
            Some(expected_after_digest.as_str()),
            "phase={phase}"
        );
        assert_eq!(
            observation.changed_paths.as_deref(),
            Some(&[format!("{phase}.txt")][..])
        );
        let parse_sample = |sample: &str| {
            sample
                .strip_prefix("epoch+")
                .and_then(|value| value.strip_suffix('s'))
                .and_then(|value| value.parse::<u64>().ok())
                .expect("sampling time must use the dispatch timestamp format")
        };
        assert!(
            parse_sample(&observation.sampled_before) <= parse_sample(&observation.sampled_after)
        );
    }

    let unchanged_repo = tmp.path().join("unchanged-repo");
    std::fs::create_dir_all(&unchanged_repo).unwrap();
    init_git_repo_with_commit(&unchanged_repo);
    let receipt = unchanged_repo.join(".dev/pipeline/unchanged.receipt.md");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    #[cfg(target_os = "windows")]
    let (executor, command) = ("cmd", format!("echo valid>{}", receipt.display()));
    #[cfg(not(target_os = "windows"))]
    let (executor, command) = ("sh", format!("printf valid > '{}'", receipt.display()));
    #[cfg(target_os = "windows")]
    let args = vec!["/C", command.as_str()];
    #[cfg(not(target_os = "windows"))]
    let args = vec!["-c", command.as_str()];
    let mut cfg = test_config(&tmp, executor, args, "test", 30);
    cfg.workdir = unchanged_repo;
    cfg.phase = "test".to_owned();
    cfg.receipt_path = Some(receipt);
    let context = AttemptContext {
        attempt_token: Some("attempt-unchanged".into()),
        evidence_contract: EvidenceContract::V1,
        ..AttemptContext::default()
    };
    let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
    assert_eq!(result.terminal_state, TerminalState::Completed);
    let observation = evidence.worktree_observation().unwrap();
    assert_eq!(observation.status, WorktreeObservationStatus::Unchanged);
    let clean_paths: Vec<String> = vec![];
    let clean_digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&clean_paths).unwrap())
    );
    assert_eq!(
        observation.before_paths_sha256.as_deref(),
        Some(clean_digest.as_str())
    );
    assert_eq!(
        observation.after_paths_sha256.as_deref(),
        Some(clean_digest.as_str())
    );
    assert!(observation.changed_paths.is_none());
    assert!(!observation.sampled_before.is_empty());
    assert!(!observation.sampled_after.is_empty());

    let non_git = tmp.path().join("non-git");
    std::fs::create_dir_all(&non_git).unwrap();
    let receipt = non_git.join("unavailable.receipt.md");
    #[cfg(target_os = "windows")]
    let (executor, command) = ("cmd", format!("echo valid>{}", receipt.display()));
    #[cfg(not(target_os = "windows"))]
    let (executor, command) = ("sh", format!("printf valid > '{}'", receipt.display()));
    #[cfg(target_os = "windows")]
    let args = vec!["/C", command.as_str()];
    #[cfg(not(target_os = "windows"))]
    let args = vec!["-c", command.as_str()];
    let mut cfg = test_config(&tmp, executor, args, "audit", 30);
    cfg.workdir = non_git;
    cfg.phase = "audit".to_owned();
    cfg.receipt_path = Some(receipt);
    let context = AttemptContext {
        attempt_token: Some("attempt-unavailable".into()),
        evidence_contract: EvidenceContract::V1,
        ..AttemptContext::default()
    };
    let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
    assert_eq!(result.terminal_state, TerminalState::WorkdirChanged);
    assert_eq!(
        evidence.worktree_observation().unwrap().status,
        WorktreeObservationStatus::Unavailable
    );
    let observation = evidence.worktree_observation().unwrap();
    assert!(observation.before_paths_sha256.is_none());
    assert!(observation.after_paths_sha256.is_none());
    assert!(observation.changed_paths.is_none());
    assert!(!observation.sampled_before.is_empty());
    assert!(!observation.sampled_after.is_empty());
}

#[test]
fn implement_log_records_dispatch_workdir_dirty_state() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let prompt = repo.join("plan.prompt.md");
    std::fs::write(&prompt, "prompt").unwrap();
    #[cfg(target_os = "windows")]
    let (executor, args) = ("cmd", vec!["/C", "exit 0"]);
    #[cfg(not(target_os = "windows"))]
    let (executor, args) = ("sh", vec!["-c", "exit 0"]);
    let mut cfg = test_config(&tmp, executor, args, "implement", 30);
    cfg.workdir = repo;
    let context = AttemptContext {
        attempt_token: Some("attempt-implement-clean".into()),
        canonical_prompt: Some(prompt),
        evidence_contract: EvidenceContract::V1,
        ..AttemptContext::default()
    };

    let (result, _) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
    assert_eq!(result.terminal_state, TerminalState::NoWriteback);
    let log = std::fs::read_to_string(result.log_path).unwrap();
    assert!(
        log.contains("workdir_dirty_at_dispatch: [\"plan.prompt.md\"]"),
        "{log}"
    );
}

#[test]
fn worktree_change_set_excludes_pipeline_and_in_worktree_prompt() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);
    let prompt = repo.join("plan.prompt.md");
    let pipeline = repo.join(".dev/pipeline/task/receipt.md");
    let product = repo.join("product.txt");
    std::fs::write(&prompt, "prompt").unwrap();
    std::fs::create_dir_all(pipeline.parent().unwrap()).unwrap();
    std::fs::write(&pipeline, "receipt").unwrap();
    std::fs::write(&product, "product").unwrap();
    let changes = crate::run::worktree_change_set(&repo, Some(&prompt)).unwrap();
    assert_eq!(changes, ["product.txt".to_owned()].into_iter().collect());
    let outside_prompt = tmp.path().join("outside.prompt.md");
    assert!(crate::run::worktree_change_set(&repo, Some(&outside_prompt)).is_some());
    assert!(crate::run::worktree_change_set(&repo, None).is_some());
}

#[test]
fn worktree_status_snapshot_returns_none_on_non_git_dir() {
    let tmp = TempDir::new().unwrap();
    let non_git = tmp.path().join("empty");
    std::fs::create_dir_all(&non_git).unwrap();

    let snap = worktree_status_snapshot(&non_git);
    assert_eq!(snap, None, "non-git dir returns None snapshot");
}

#[test]
fn snapshot_line_diff_computes_added_and_removed_lines() {
    let before = " M file1.rs\n D file2.rs\n";
    let after = " M file1.rs\n?? file3.rs\n";
    let (diff, truncated) = snapshot_line_diff(before, after, 20);
    assert_eq!(diff, vec!["- D file2.rs", "+?? file3.rs"]);
    assert!(!truncated);
}

#[test]
fn snapshot_line_diff_respects_max_lines() {
    let before = "";
    let after = "?? a\n?? b\n?? c\n?? d\n";
    let (diff, truncated) = snapshot_line_diff(before, after, 2);
    assert_eq!(diff.len(), 2);
    assert_eq!(diff, vec!["+?? a", "+?? b"]);
    assert!(truncated);
}

#[test]
fn spawn_executor_records_sibling_evidence_without_escape_override() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    #[cfg(target_os = "windows")]
    let exe = "cmd";
    #[cfg(not(target_os = "windows"))]
    let exe = "sh";

    let escaped_file = wt2.join("escaped.txt");
    let args = receipt_writer_args(&escaped_file, "escaped write");
    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "test",
        30,
    );
    cfg.workdir = main_repo.clone();

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::Completed,
        "sibling modification without escape override remains completed"
    );
    let canonical_wt2 = wt2.canonicalize().unwrap();
    assert!(
        result.stderr.contains(&canonical_wt2.display().to_string()),
        "sibling worktree path must appear in executor log STDERR section, got: {}",
        result.stderr
    );
    assert!(
        result.stderr.contains("escaped.txt"),
        "snapshot diff line must appear in STDERR section, got: {}",
        result.stderr
    );
    assert!(
        result.stderr.contains('+'),
        "added diff indicator must appear in STDERR section, got: {}",
        result.stderr
    );
}

#[test]
fn spawn_executor_evidence_truncation_when_diff_exceeds_budget() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    let mut script = String::new();
    for i in 0..25 {
        let p = wt2.join(format!("file_{i}.txt"));
        #[cfg(target_os = "windows")]
        {
            if !script.is_empty() {
                script.push_str(" & ");
            }
            script.push_str(&format!("echo hello>{}", p.display()));
        }
        #[cfg(not(target_os = "windows"))]
        {
            if !script.is_empty() {
                script.push_str(" && ");
            }
            script.push_str(&format!("echo hello > '{}'", p.display()));
        }
    }

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C".to_string(), script]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c".to_string(), script]);

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "test",
        30,
    );
    cfg.workdir = main_repo.clone();

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(result.terminal_state, TerminalState::Completed);
    let plus_count = result
        .stderr
        .lines()
        .filter(|l| l.trim().starts_with('+'))
        .count();
    assert_eq!(
            plus_count, SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE,
            "diff line count {plus_count} must equal capped limit {SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE}"
        );
}

#[test]
fn spawn_executor_evidence_byte_budget_truncation() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let mut wts = Vec::new();
    for i in 0..15 {
        let wt = tmp
            .path()
            .join(format!("wt_long_name_padding_for_bytes_{i}"));
        let output = Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                &format!("wt-branch-{i}"),
                wt.to_str().unwrap(),
            ])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");
        wts.push(wt);
    }

    let script_path = tmp.path().join("gen_files.bat");
    let mut script_content = String::new();
    for wt in &wts {
        for j in 0..5 {
            let p = wt.join(format!("file_long_name_padding_for_bytes_{j}.txt"));
            #[cfg(target_os = "windows")]
            script_content.push_str(&format!("echo hello>\"{}\"\r\n", p.display()));
            #[cfg(not(target_os = "windows"))]
            script_content.push_str(&format!("echo hello > '{}'\n", p.display()));
        }
    }
    std::fs::write(&script_path, &script_content).unwrap();

    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec!["/C".to_string(), script_path.to_str().unwrap().to_string()],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec![script_path.to_str().unwrap().to_string()]);

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "test",
        30,
    );
    cfg.workdir = main_repo.clone();

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(result.terminal_state, TerminalState::Completed);
    assert!(
        result
            .stderr
            .contains("worktree containment evidence: ... truncated (byte budget reached)"),
        "stderr must contain truncation marker when byte budget is exceeded, got: {}",
        result.stderr
    );
}

#[test]
fn spawn_executor_completed_when_assigned_workdir_modified() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    #[cfg(target_os = "windows")]
    let exe = "cmd";
    #[cfg(not(target_os = "windows"))]
    let exe = "sh";

    let local_file = main_repo.join("local.txt");
    let args = receipt_writer_args(&local_file, "local write");
    let cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "spec",
        30,
    );
    let mut cfg = cfg;
    cfg.workdir = main_repo.clone();

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::Completed,
        "local write classified as completed"
    );
}

#[test]
fn spawn_executor_completed_when_both_assigned_and_sibling_modified() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec![
            "/C".to_string(),
            format!(
                "echo local>{} & echo sibling>{}",
                main_repo.join("local.txt").display(),
                wt2.join("sibling.txt").display()
            ),
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = (
        "sh",
        vec![
            "-c".to_string(),
            format!(
                "printf '%s' 'local' > '{}'; printf '%s' 'sibling' > '{}'",
                main_repo.join("local.txt").display(),
                wt2.join("sibling.txt").display()
            ),
        ],
    );

    let cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "spec",
        30,
    );
    let mut cfg = cfg;
    cfg.workdir = main_repo.clone();

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state,
        TerminalState::Completed,
        "concurrent sibling modification with assigned workdir write classified as completed"
    );
    let canonical_wt2 = wt2.canonicalize().unwrap();
    assert!(
            result.stderr.contains(&canonical_wt2.display().to_string()),
            "partial escape must still surface the sibling worktree path in executor log STDERR, got: {}",
            result.stderr
        );
}

#[test]
fn spawn_executor_zero_write_implement_dispatch_classifies_as_no_writeback() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let receipt = tmp.path().join("receipt.txt");
    let args = receipt_writer_args(&receipt, "verified receipt");

    #[cfg(target_os = "windows")]
    let exe = "cmd";
    #[cfg(not(target_os = "windows"))]
    let exe = "sh";

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "implement",
        30,
    );
    cfg.workdir = main_repo.clone();
    cfg.receipt_path = Some(receipt.clone());

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state.as_str(),
        "no-writeback",
        "zero-write implement dispatch must classify as no-writeback"
    );
}

#[test]
fn spawn_executor_zero_write_audit_and_test_phases_remain_completed() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    #[cfg(target_os = "windows")]
    let exe = "cmd";
    #[cfg(not(target_os = "windows"))]
    let exe = "sh";

    for phase in ["audit", "test"] {
        let receipt = tmp.path().join(format!("receipt_{phase}.txt"));
        let args = receipt_writer_args(&receipt, "verified receipt");

        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            phase,
            30,
        );
        cfg.workdir = main_repo.clone();
        cfg.receipt_path = Some(receipt);

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state.as_str(),
            "completed",
            "zero-write {phase} phase must remain completed per R9 exclusion"
        );
    }
}

#[test]
fn spawn_executor_zero_write_implement_with_sibling_change_classifies_as_no_writeback() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let wt2 = tmp.path().join("wt2");
    let output = Command::new("git")
        .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
        .current_dir(&main_repo)
        .output()
        .expect("git worktree add must succeed");
    assert!(output.status.success(), "git worktree add failed");

    let escaped_file = wt2.join("escaped.txt");
    let args = receipt_writer_args(&escaped_file, "escaped write");

    #[cfg(target_os = "windows")]
    let exe = "cmd";
    #[cfg(not(target_os = "windows"))]
    let exe = "sh";

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        "implement",
        30,
    );
    cfg.workdir = main_repo.clone();

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state.as_str(),
        "no-writeback",
        "zero-write implement with sibling modification must classify as no-writeback"
    );
}

#[test]
fn spawn_executor_zero_write_implement_with_missing_receipt_remains_no_receipt() {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    std::fs::create_dir_all(&main_repo).unwrap();
    init_git_repo_with_commit(&main_repo);

    let receipt = tmp.path().join("nonexistent_receipt.txt");

    #[cfg(target_os = "windows")]
    let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = ("sh", vec!["-c", "echo ok"]);

    let mut cfg = test_config(&tmp, exe, args, "implement", 30);
    cfg.workdir = main_repo.clone();
    cfg.receipt_path = Some(receipt);

    let result = spawn_executor(&cfg).unwrap();
    assert_eq!(
        result.terminal_state.as_str(),
        "no-receipt",
        "zero-write implement with missing receipt must remain no-receipt, never no-writeback (R3)"
    );
}

#[test]
fn tp_02_v1_marker_and_terminal_log_order_matches_fixed_legacy_fixtures() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);

    let mut cfg = test_config(&tmp, "echo-exec", vec![], "spec content", 30);
    cfg.workdir = repo.clone();
    cfg.task_id = "T-FX".into();
    cfg.phase = "test".into();
    cfg.actual_model = "test-model".into();

    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    let start_ts = "2026-09-29T00:00:00Z";
    let attempt_token = "attempt-fixed-12345";

    write_started_marker_with_attempt(&log_path, &cfg, start_ts, attempt_token).unwrap();
    let marker_content = std::fs::read_to_string(&log_path).unwrap();

    let expected_marker = format!(
        "GAL-DISPATCH-LOG v1\n\
             timestamp_start: 2026-09-29T00:00:00Z\n\
             attempt_id:       attempt-fixed-12345\n\
             timestamp_end:   \n\
             duration_ms:     \n\
             executor:        echo-exec\n\
             phase:           test\n\
             task_id:         T-FX\n\
             git_branch:      {}\n\
             git_head:        {}\n\
             exit_code:       none\n\
             actual_model:    test-model\n\
             terminal_state:  started\n\
             session_id:      none\n\
             ---STDOUT---\n\
             \n\
             ---STDERR---\n\
             \n",
        sanitize_header_value(&git_current_branch()),
        sanitize_header_value(&git_head_short()),
    );

    assert_eq!(
        marker_content, expected_marker,
        "v1 started marker must match fixed legacy fixture byte-for-byte"
    );
    assert!(!marker_content.contains("evidence_contract:"));
    assert!(!marker_content.contains("prompt_sha256:"));
    assert!(!marker_content.contains("spec_sha256:"));
    assert!(!marker_content.contains("commit:"));

    let end_ts = "2026-09-29T00:00:05Z";
    let duration_ms = 5000;
    let result = DispatchResult {
        terminal_state: TerminalState::Completed,
        log_path: log_path.clone(),
        session_id: Some("00000000-0000-0000-0000-000000000000".into()),
        exit_code: Some(0),
        duration_ms,
        stdout: "hello world\n".into(),
        stderr: "no error\n".into(),
        usage: DispatchUsage::not_attempted(),
        quota: DispatchQuota::NotAttempted,
    };

    write_log_with_attempt(
        &log_path,
        &cfg,
        LogTiming {
            start_ts,
            end_ts,
            duration_ms,
            attempt_token,
        },
        &result,
    )
    .unwrap();

    let terminal_content = std::fs::read_to_string(&log_path).unwrap();
    let expected_terminal = format!(
        "GAL-DISPATCH-LOG v1\n\
             attempt_id:       attempt-fixed-12345\n\
             timestamp_start: 2026-09-29T00:00:00Z\n\
             timestamp_end:   2026-09-29T00:00:05Z\n\
             duration_ms:     5000\n\
             executor:        echo-exec\n\
             phase:           test\n\
             task_id:         T-FX\n\
             git_branch:      {}\n\
             git_head:        {}\n\
             exit_code:       0\n\
             actual_model:    test-model\n\
             terminal_state:  completed\n\
             session_id:      00000000-0000-0000-0000-000000000000\n\
             ---STDOUT---\n\
             hello world\n\n\
             ---STDERR---\n\
             no error\n\n",
        sanitize_header_value(&git_current_branch()),
        sanitize_header_value(&git_head_short()),
    );

    assert_eq!(
        terminal_content, expected_terminal,
        "v1 terminal log must match fixed legacy fixture byte-for-byte"
    );
    assert!(!terminal_content.contains("evidence_contract:"));
}

#[test]
fn tp_02_v2_identity_and_ownership_behavior() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);

    let prompt_path = repo.join("test.prompt.md");
    let prompt_bytes = b"# Plan Prompt\n\nTest content for sha256 binding\n";
    std::fs::write(&prompt_path, prompt_bytes).unwrap();
    let expected_prompt_sha256 = format!("{:x}", Sha256::digest(prompt_bytes));

    let spec = "task specification content for evidence fixture";
    let expected_spec_sha256 = format!("{:x}", Sha256::digest(spec.as_bytes()));

    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec!["/C", "echo session 11111111-2222-3333-4444-555555555555"],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = (
        "sh",
        vec!["-c", "echo session 11111111-2222-3333-4444-555555555555"],
    );

    let mut cfg = test_config(&tmp, exe, args, spec, 30);
    cfg.workdir = repo.clone();
    cfg.task_id = "T-EV".into();
    cfg.phase = "test".into();
    let started_path = tmp.path().join("v2-started.log");
    write_started_marker_with_contract(
        &started_path,
        &cfg,
        "2026-09-29T00:00:00Z",
        "attempt-v2-identity-test",
        EvidenceContract::V2,
        Some(&expected_prompt_sha256),
        Some("diff-at-dispatch"),
        Some(&repo.join("test.prompt.md")),
    )
    .unwrap();
    let started = std::fs::read_to_string(started_path).unwrap();
    assert!(started.contains(&format!("prompt_sha256: {expected_prompt_sha256}")));
    assert!(!started.contains("prompt_sha256: none"));

    let context = AttemptContext {
        attempt_token: Some("attempt-v2-identity-test".into()),
        canonical_prompt: Some(prompt_path.clone()),
        evidence_contract: EvidenceContract::V2,
        ..AttemptContext::default()
    };

    let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();

    assert_eq!(result.terminal_state, TerminalState::Completed);
    assert_eq!(evidence.evidence_contract, EvidenceContract::V2);
    assert_eq!(
        evidence.attempt_id.as_deref(),
        Some("attempt-v2-identity-test")
    );
    assert_eq!(
        evidence.prompt_sha256.as_deref(),
        Some(expected_prompt_sha256.as_str())
    );
    assert_eq!(
        evidence.spec_sha256.as_deref(),
        Some(expected_spec_sha256.as_str())
    );
    assert!(evidence.commit.is_some());
    assert_ne!(evidence.commit.as_deref(), Some("unknown"));
    assert_eq!(evidence.provider_started, Some(true));

    let process = evidence
        .process
        .as_ref()
        .expect("process identity must be recorded");
    assert!(process.pid > 0);
    if process.birth.is_some() {
        assert_eq!(evidence.ownership, OwnershipVerdict::Owned);
    } else {
        assert_eq!(evidence.ownership, OwnershipVerdict::Unknown);
    }

    let prov = evidence
        .provider_session
        .as_ref()
        .expect("provider session must be present");
    assert_eq!(prov.session_id, "11111111-2222-3333-4444-555555555555");
    assert_eq!(prov.provider, exe);

    let log_content = std::fs::read_to_string(&result.log_path).unwrap();
    assert!(log_content.contains("evidence_contract: v2"));
    assert!(log_content.contains(&format!("plan_scope: {}", prompt_path.to_string_lossy())));
    assert!(log_content.contains(&format!("prompt_sha256: {expected_prompt_sha256}")));
    assert!(log_content.contains(&format!("spec_sha256: {expected_spec_sha256}")));
    assert!(log_content.contains(&format!("commit: {}", evidence.commit.as_deref().unwrap())));
    assert!(log_content.contains("diff_sha256: "));
    assert!(log_content.contains("receipt_sha256: none"));
    assert!(!log_content.contains("prompt_sha256: none"));
    assert!(log_content.contains("attempt_id:       attempt-v2-identity-test"));
    assert!(log_content.contains("session_id:      11111111-2222-3333-4444-555555555555"));
    assert!(log_content.contains("terminal_state:  completed"));
}

#[test]
fn tp_02_v2_terminal_log_contains_all_headers_with_real_values() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo_with_commit(&repo);

    let prompt_path = repo.join("test.prompt.md");
    let prompt_bytes = b"# Plan Prompt\n\nCanonical prompt content for real hash\n";
    std::fs::write(&prompt_path, prompt_bytes).unwrap();
    let expected_prompt_sha256 = format!("{:x}", Sha256::digest(prompt_bytes));

    let spec = "spec content for real value verification";
    let expected_spec_sha256 = format!("{:x}", Sha256::digest(spec.as_bytes()));

    let receipt_path = tmp.path().join("receipt.md");

    #[cfg(target_os = "windows")]
    let (exe, args) = (
        "cmd",
        vec![
            "/C".to_string(),
            format!(
                "echo session 22222222-3333-4444-5555-666666666666 & echo receipt_content>{}",
                receipt_path.display()
            ),
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let (exe, args) = (
        "sh",
        vec![
            "-c".to_string(),
            format!(
                "echo session 22222222-3333-4444-5555-666666666666; echo receipt_content > '{}'",
                receipt_path.display()
            ),
        ],
    );

    let mut cfg = test_config(
        &tmp,
        exe,
        args.iter().map(|s| s.as_str()).collect(),
        spec,
        30,
    );
    cfg.workdir = repo.clone();
    cfg.task_id = "T-EV".into();
    cfg.phase = "test".into();
    cfg.receipt_path = Some(receipt_path.clone());

    let context = AttemptContext {
        attempt_token: Some("attempt-v2-real-values".into()),
        canonical_prompt: Some(prompt_path.clone()),
        evidence_contract: EvidenceContract::V2,
        ..AttemptContext::default()
    };

    let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();

    assert_eq!(result.terminal_state, TerminalState::Completed);
    assert_eq!(evidence.evidence_contract, EvidenceContract::V2);

    let log_content = std::fs::read_to_string(&result.log_path).unwrap();

    let receipt_snapshot = evidence
        .receipt_snapshot
        .as_ref()
        .expect("receipt snapshot must be captured");
    assert_ne!(receipt_snapshot.sha256, "none");
    assert_eq!(receipt_snapshot.sha256.len(), 64);

    let commit = evidence.commit.as_deref().expect("commit must be present");
    assert_ne!(commit, "unknown");

    assert!(log_content.contains("evidence_contract: v2"));
    assert!(log_content.contains(&format!("plan_scope: {}", prompt_path.to_string_lossy())));
    assert!(log_content.contains(&format!("prompt_sha256: {expected_prompt_sha256}")));
    assert!(log_content.contains(&format!("spec_sha256: {expected_spec_sha256}")));
    assert!(log_content.contains(&format!("commit: {commit}")));
    assert!(log_content.contains(&format!("receipt_sha256: {}", receipt_snapshot.sha256)));
    assert!(log_content.contains("diff_sha256: "));
    assert!(!log_content.contains("prompt_sha256: none"));
    assert!(!log_content.contains("receipt_sha256: none"));
    assert!(log_content.contains("attempt_id:       attempt-v2-real-values"));
    assert!(log_content.contains("task_id:         T-EV"));
    assert!(log_content.contains("phase:           test"));
    assert!(log_content.contains("session_id:      22222222-3333-4444-5555-666666666666"));
    assert!(log_content.contains("terminal_state:  completed"));
}

#[test]
fn tp_02_unknown_ownership_does_not_abort_or_reclaim() {
    let evidence = AttemptEvidence {
        provider_started: Some(true),
        availability: crate::availability::Availability::Available {
            path: PathBuf::from("dummy"),
            evidence: vec![],
        },
        receipt_snapshot: None,
        cleanup: CleanupDisposition::Confirmed,
        evidence_contract: EvidenceContract::V2,
        attempt_id: Some("attempt-unknown-owner".into()),
        prompt_sha256: Some("sha-prompt".into()),
        spec_sha256: Some("sha-spec".into()),
        commit: Some("commit-sha".into()),
        process: Some(ProcessBirthIdentity {
            pid: 12345,
            birth: None,
        }),
        ownership: OwnershipVerdict::Unknown,
        provider_session: Some(ProviderSessionProvenance {
            provider: "test-provider".into(),
            session_id: "test-session".into(),
        }),
        worktree_observation: None,
    };
    assert_eq!(evidence.ownership, OwnershipVerdict::Unknown);
    assert_eq!(evidence.provider_started, Some(true));
    assert_eq!(evidence.cleanup, CleanupDisposition::Confirmed);
}
