use super::*;

#[test]
fn shell_quote_wraps_plain_string() {
    assert_eq!(shell_quote("hello"), "'hello'");
}

#[test]
fn shell_quote_escapes_single_quotes() {
    assert_eq!(shell_quote("it's"), r#"'it'\''s'"#);
}

#[test]
fn shell_quote_handles_spaces() {
    assert_eq!(shell_quote("a b"), "'a b'");
}

#[test]
fn remote_shared_target_uses_slot_zero_under_the_remote_workdir() {
    let prefix =
        remote_target_dir_prefix("/srv/repo/", Path::new(".dev/plans/feat-one.prompt.md")).unwrap();
    assert_eq!(
        prefix,
        "CARGO_TARGET_DIR='/srv/repo/.dev/pipeline/feat-one/cargo-target-base'; \
             export CARGO_TARGET_DIR; "
    );
    assert!(!prefix.contains(".cargo-target"));
}

#[test]
fn remote_shared_target_scope_matches_the_local_scope_for_odd_slugs_and_md_sources() {
    let odd = remote_target_dir_prefix("/srv/repo", Path::new(".dev/plans/feat one!.md")).unwrap();
    assert!(odd.contains("/srv/repo/.dev/pipeline/feat-one/cargo-target-base"));
    let local =
        crate::dispatch::plan_scope_from_prompt(Path::new(".dev/plans/feat one!.md")).unwrap();
    assert_eq!(local, "feat-one");
}

#[test]
fn remote_shared_target_is_absent_for_a_refused_scope() {
    for name in [".hidden.prompt.md", "12345678.prompt.md", ".md"] {
        let path = Path::new(".dev/plans").join(name);
        assert_eq!(remote_target_dir_prefix("/srv/repo", &path), None, "{name}");
    }
}

#[test]
fn remote_command_composes_cd_and_executor_with_args() {
    let cmd = remote_command(
        "/home/user/gal-remote",
        "claude",
        &[
            "-p".to_string(),
            "--model".to_string(),
            "claude-sonnet-4-6".to_string(),
        ],
    );
    assert_eq!(
        cmd,
        "cd '/home/user/gal-remote' && 'claude' '-p' '--model' 'claude-sonnet-4-6'"
    );
}

#[test]
fn remote_command_escapes_arg_with_quote() {
    let cmd = remote_command("/wd", "claude", &["it's".to_string()]);
    assert!(cmd.contains(r#"'it'\''s'"#));
}

#[test]
fn managed_remote_receipt_is_invalidated_before_executor() {
    let cmd = remote_command_with_receipt_freshness(
        "/wd",
        "claude",
        &["--model".to_string(), "sonnet".to_string()],
        Some(".dev/pipeline/plan-fixture/plan/current-task-test.receipt.md"),
    );
    let symlink_check = cmd
        .find("test ! -L '.dev/pipeline/plan-fixture/plan'")
        .unwrap();
    let invalidation = cmd
        .find("rm -f -- '.dev/pipeline/plan-fixture/plan/current-task-test.receipt.md'")
        .unwrap();
    let executor = cmd.find("'claude' '--model' 'sonnet'").unwrap();
    assert!(symlink_check < invalidation && invalidation < executor);
    assert!(cmd.contains(REMOTE_RECEIPT_FRESHNESS_MARKER));
}

#[test]
fn external_remote_receipt_requires_nonexistence_before_executor() {
    let cmd = remote_command_with_receipt_freshness(
        "/wd",
        "claude",
        &[],
        Some("evidence/custom.receipt.md"),
    );
    let guard = cmd.find("test ! -e 'evidence/custom.receipt.md'").unwrap();
    let executor = cmd.find("'claude'").unwrap();
    assert!(guard < executor);
    assert!(!cmd.contains("rm -f -- 'evidence/custom.receipt.md'"));
    assert!(cmd.contains("test ! -L 'evidence'"));
    assert!(cmd.contains("test ! -L 'evidence/custom.receipt.md'"));
}

#[test]
fn tp_02_ssh_direct_child_receipt_is_invalidated() {
    let cmd = remote_command_with_receipt_freshness(
        "/wd",
        "claude",
        &[],
        Some(".dev/pipeline/direct.receipt.md"),
    );
    assert!(cmd.contains("rm -f -- '.dev/pipeline/direct.receipt.md'"));
    assert!(!cmd.contains("test ! -e '.dev/pipeline/direct.receipt.md'"));
}

#[test]
fn tp_02_ssh_non_receipt_under_pipeline_fails_closed() {
    let cmd = remote_command_with_receipt_freshness(
        "/wd",
        "claude",
        &[],
        Some(".dev/pipeline/metadata.log"),
    );
    assert!(cmd.contains("test ! -e '.dev/pipeline/metadata.log'"));
    assert!(!cmd.contains("rm -f -- '.dev/pipeline/metadata.log'"));
}

#[test]
fn unsafe_remote_receipt_path_fails_before_executor_composition() {
    let cmd = remote_command_with_receipt_freshness(
        "/wd",
        "claude",
        &[],
        Some(".dev/pipeline/plan-fixture/../../outside.receipt.md"),
    );
    assert!(cmd.contains(REMOTE_RECEIPT_FRESHNESS_MARKER));
    assert!(cmd.contains("exit 73"));
    assert!(!cmd.contains("claude"));
}

#[test]
fn remote_receipt_lease_is_atomic_and_persists_past_executor() {
    let lease = RemoteReceiptLease::new(".dev/pipeline/plan-fixture/plan/task.receipt.md");
    let cmd = remote_command_with_receipt_lease("/wd", "claude", &[], Some(&lease));
    let acquire = cmd.find(&format!("mkdir -- '{}'", lease.lock_rel)).unwrap();
    let invalidate = cmd
        .find("rm -f -- '.dev/pipeline/plan-fixture/plan/task.receipt.md'")
        .unwrap();
    let executor = cmd.find("'claude'").unwrap();
    assert!(acquire < invalidate && invalidate < executor);
    assert!(!cmd.contains("trap "));
    assert!(cmd.contains(&format!("lock={}", lease.lock_rel)));
    let cleanup = lease.cleanup_command("/wd");
    assert!(cleanup.contains(&lease.owner_token));
    assert!(cleanup.contains(&lease.lock_rel));
}

#[test]
fn executor_exit_73_is_preserved_exactly() {
    let cmd = remote_command_with_receipt_freshness(
        "/wd",
        "claude",
        &[],
        Some(".dev/pipeline/plan-fixture/plan/task.receipt.md"),
    );
    assert!(cmd.ends_with("'claude'"));
    assert!(!cmd.contains("exit 74"));
}

#[test]
fn absent_receipt_keeps_remote_command_byte_compatible() {
    let baseline = remote_command("/wd", "claude", &["arg".to_string()]);
    assert_eq!(
        remote_command_with_receipt_freshness("/wd", "claude", &["arg".to_string()], None),
        baseline
    );
}

#[test]
fn ssh_args_includes_batch_mode_and_target() {
    let args = ssh_args("user@build-box", "echo hi");
    assert_eq!(
        args,
        vec!["-o", "BatchMode=yes", "user@build-box", "echo hi"]
    );
}

#[test]
fn remote_receipt_path_joins_workdir_and_relative_path() {
    assert_eq!(
        remote_receipt_path(
            "/home/user/gal-remote",
            ".dev/pipeline/plan-fixture/example-task.receipt.md"
        ),
        "/home/user/gal-remote/.dev/pipeline/plan-fixture/example-task.receipt.md"
    );
}

#[test]
fn remote_receipt_path_trims_trailing_slash_on_workdir() {
    assert_eq!(
        remote_receipt_path("/home/user/gal-remote/", "rel.md"),
        "/home/user/gal-remote/rel.md"
    );
}

#[test]
fn guard_command_checks_head_and_clean_tree() {
    let cmd = guard_command("/wd", "abc123");
    assert!(cmd.contains("git rev-parse HEAD"));
    assert!(cmd.contains("'abc123'"));
    assert!(cmd.contains("git status --porcelain"));
    assert!(cmd.contains("PARITY_OK"));
}

#[test]
fn receipt_fetch_command_rechecks_links_and_regular_file_before_cat() {
    let cmd = receipt_fetch_command(
        "/home/user/gal-remote",
        ".dev/pipeline/plan-fixture/example-task-test.receipt.md",
    );
    let parent_guard = cmd.find("test ! -L '.dev/pipeline/plan-fixture'").unwrap();
    let final_guard = cmd
        .find("test ! -L '.dev/pipeline/plan-fixture/example-task-test.receipt.md'")
        .unwrap();
    let regular = cmd
        .find("test -f '.dev/pipeline/plan-fixture/example-task-test.receipt.md'")
        .unwrap();
    let cat = cmd
        .find("cat -- '.dev/pipeline/plan-fixture/example-task-test.receipt.md'")
        .unwrap();
    assert!(cmd.starts_with("cd '/home/user/gal-remote'"));
    assert!(parent_guard < final_guard && final_guard < regular && regular < cat);
}

#[test]
fn bounded_command_output_completes_and_times_out() {
    #[cfg(target_os = "windows")]
    let success = {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "echo ok"]);
        command
    };
    #[cfg(not(target_os = "windows"))]
    let success = {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "printf ok"]);
        command
    };
    assert!(matches!(
        bounded_command_output(success, Duration::from_secs(2)),
        BoundedCommandOutput::Completed { success: true, .. }
    ));

    #[cfg(target_os = "windows")]
    let timeout = {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "ping -n 3 127.0.0.1 >NUL"]);
        command
    };
    #[cfg(not(target_os = "windows"))]
    let timeout = {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "sleep 2"]);
        command
    };
    assert!(matches!(
        bounded_command_output(timeout, Duration::from_millis(20)),
        BoundedCommandOutput::TimedOut { .. }
    ));
}

#[test]
fn capped_drain_continues_reading_but_bounds_retained_bytes() {
    let below = drain_capped(std::io::Cursor::new(vec![7_u8; 8]), 16);
    assert_eq!(below.bytes.len(), 8);
    assert!(!below.overflowed);

    let above = drain_capped(std::io::Cursor::new(vec![9_u8; 32]), 16);
    assert_eq!(above.bytes.len(), 16);
    assert!(above.overflowed);
    assert!(!above.read_failed);
}

#[test]
fn capped_drain_distinguishes_read_error_from_clean_eof() {
    struct FailingReader(bool);
    impl std::io::Read for FailingReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.0 {
                return Err(std::io::Error::other("synthetic read failure"));
            }
            self.0 = true;
            buffer[..4].copy_from_slice(b"part");
            Ok(4)
        }
    }

    let partial = drain_capped(FailingReader(false), 16);
    assert_eq!(partial.bytes, b"part");
    assert!(partial.read_failed);
}

#[test]
fn post_reasons_preserve_primary_and_cleanup_failures() {
    let mut reason = None;
    append_post_reason(&mut reason, "remote-receipt-fetch-failed");
    append_post_reason(&mut reason, "remote-receipt-lease-cleanup-failed");
    assert_eq!(
        reason.as_deref(),
        Some("remote-receipt-fetch-failed+remote-receipt-lease-cleanup-failed")
    );
}

#[test]
fn derive_receipt_rel_path_strips_workdir_prefix() {
    let workdir = PathBuf::from("/tmp/gal-workdir");
    let receipt = PathBuf::from("/tmp/gal-workdir/.dev/pipeline/plan-fixture/example.receipt.md");
    assert_eq!(
        derive_receipt_rel_path(&receipt, &workdir),
        Some(".dev/pipeline/plan-fixture/example.receipt.md".to_string())
    );
}

#[test]
fn derive_receipt_rel_path_preserves_relative_receipt() {
    let workdir = PathBuf::from("/tmp/gal-workdir");
    let receipt = PathBuf::from(".dev/pipeline/plan-fixture/example.receipt.md");
    assert_eq!(
        derive_receipt_rel_path(&receipt, &workdir),
        Some(".dev/pipeline/plan-fixture/example.receipt.md".to_string())
    );
}

#[test]
fn local_git_head_returns_a_full_sha_inside_a_git_repo() {
    // This crate lives inside the gal git repo/worktree, so `git rev-parse HEAD`
    // resolves upward from any subdirectory — no fixture repo needed.
    let cwd = std::env::current_dir().unwrap();
    if let Some(head) = local_git_head(&cwd) {
        assert_eq!(head.len(), 40, "expected a full 40-char SHA, got: {head}");
        assert!(head.chars().all(|c| c.is_ascii_hexdigit()));
    }
    // If this ever runs outside a git checkout (e.g. an extracted release tarball),
    // `local_git_head` degrades to `None` rather than panicking — nothing to assert.
}

#[test]
fn derive_receipt_rel_path_none_for_explicit_absolute_outside_workdir() {
    let workdir = PathBuf::from("/tmp/gal-workdir");
    let receipt = PathBuf::from("/etc/somewhere/else.receipt.md");
    assert_eq!(derive_receipt_rel_path(&receipt, &workdir), None);
}

#[test]
fn preexisting_external_local_receipt_is_detected_without_touching_it() {
    let tmp = tempfile::TempDir::new().unwrap();
    let managed = tmp
        .path()
        .join(".dev/pipeline/plan-fixture/managed.receipt.md");
    let external = tmp.path().join("evidence/external.md");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::create_dir_all(external.parent().unwrap()).unwrap();
    std::fs::write(&managed, "managed").unwrap();
    std::fs::write(&external, "external").unwrap();
    let prepared = prepare_receipt_path(tmp.path(), &managed).unwrap();
    assert!(!managed.exists());
    drop(prepared);
    assert!(prepare_receipt_path(tmp.path(), &external).is_err());
    assert_eq!(std::fs::read_to_string(external).unwrap(), "external");
}

#[test]
fn relative_remote_local_receipt_is_bound_to_workdir() {
    let tmp = tempfile::TempDir::new().unwrap();
    let configured = PathBuf::from(".dev/pipeline/plan-fixture/relative.receipt.md");
    let prepared = prepare_receipt_path(tmp.path(), &configured).unwrap();
    assert_eq!(prepared.path(), tmp.path().join(configured));
}

#[test]
fn diff_fetch_command_stages_diffs_then_resets() {
    let cmd = diff_fetch_command("/wd");
    assert!(cmd.contains("git add -A"));
    assert!(cmd.contains("git diff --cached --binary"));
    assert!(cmd.contains("git reset -q"));
}

#[test]
fn cleanup_command_hard_resets_and_cleans() {
    let cmd = cleanup_command("/wd");
    assert!(cmd.contains("git reset --hard -q"));
    assert!(cmd.contains("git clean -fdq"));
}
#[test]
fn sync_log_terminal_state_rewrites_completed_header() {
    let tmp = tempfile::TempDir::new().unwrap();
    let log_path = tmp.path().join("dispatch.log");
    std::fs::write(
        &log_path,
        "GAL-DISPATCH-LOG v1\nterminal_state:  completed\n---STDOUT---\n---STDERR---\nold stderr\n",
    )
    .unwrap();

    let result = crate::dispatch::DispatchResult {
        terminal_state: TerminalState::NoReceipt,
        log_path: log_path.clone(),
        session_id: None,
        exit_code: Some(0),
        duration_ms: 0,
        stdout: String::new(),
        stderr: "fresh stderr evidence".to_string(),
        usage: crate::dispatch::DispatchUsage::not_attempted(),
        quota: crate::dispatch::DispatchQuota::NotAttempted,
    };
    sync_log_postprocessing(&log_path, &result);

    let updated = std::fs::read_to_string(&log_path).unwrap();
    assert!(updated.contains("terminal_state:  no-receipt"));
    assert!(updated.contains("fresh stderr evidence"));
    assert!(!updated.contains("terminal_state:  completed"));
}

fn session_evidence_result(state: TerminalState) -> crate::dispatch::DispatchResult {
    crate::dispatch::DispatchResult {
        terminal_state: state,
        log_path: std::path::PathBuf::new(),
        session_id: None,
        exit_code: None,
        duration_ms: 0,
        stdout: String::new(),
        stderr: String::new(),
        usage: crate::dispatch::DispatchUsage::not_attempted(),
        quota: crate::dispatch::DispatchQuota::NotAttempted,
    }
}

#[test]
fn session_evidence_failure_keeps_timeout_states_and_records_reason() {
    for state in [
        TerminalState::Timeout,
        TerminalState::TimeoutNoOutput,
        TerminalState::TimeoutMidrun,
    ] {
        let mut result = session_evidence_result(state.clone());
        let mut reason = None;
        apply_session_evidence_failure(&mut result, &mut reason, "session-evidence-missing");
        assert_eq!(result.terminal_state, state);
        assert_eq!(reason.as_deref(), Some("session-evidence-missing"));
        assert!(result.stderr.contains("session-evidence-missing"));
    }
}

#[test]
fn session_evidence_failure_downgrades_non_timeout_states() {
    for state in [TerminalState::Completed, TerminalState::NoReceipt] {
        let mut result = session_evidence_result(state);
        let mut reason = None;
        apply_session_evidence_failure(&mut result, &mut reason, "session-evidence-missing");
        assert_eq!(result.terminal_state, TerminalState::DisconnectedPartial);
        assert_eq!(reason.as_deref(), Some("session-evidence-missing"));
    }
}
