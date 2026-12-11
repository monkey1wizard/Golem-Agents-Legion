use super::*;

#[test]
fn blocked_availability_never_starts_provider_and_prompt_lease_is_exclusive_per_prompt() {
    let root = tempfile::tempdir().unwrap();
    let workdir = root.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let prompt = workdir.join("prompt.md");
    std::fs::write(&prompt, "prompt").unwrap();
    let mut lease = acquire_prompt_writer_lease(&workdir, &prompt, None, "owner-a").unwrap();
    assert!(acquire_prompt_writer_lease(&workdir, &prompt, None, "owner-b").is_err());
    let other = workdir.join("other.md");
    std::fs::write(&other, "other").unwrap();
    let mut independent = acquire_prompt_writer_lease(&workdir, &other, None, "owner-c").unwrap();
    independent.release_confirmed().unwrap();
    lease.release_confirmed().unwrap();

    let config = SpawnConfig {
        executor: "definitely-absent-dispatch-fixture".into(),
        executor_args: vec![],
        spec: String::new(),
        workdir: workdir.clone(),
        timeout_secs: 1,
        task_id: "contract".into(),
        phase: "test".into(),
        actual_model: String::new(),
        log_dir: workdir.join("logs"),
        receipt_path: None,
        contract_provenance: None,
    };
    let (result, evidence) = spawn_executor_with_context(
        &config,
        Some(&AttemptContext {
            attempt_token: Some("attempt-one".into()),
            canonical_prompt: Some(prompt),
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        }),
    )
    .unwrap();
    assert_eq!(result.terminal_state, TerminalState::Unavailable);
    assert_eq!(evidence.provider_started, Some(false));
    assert!(!evidence.availability.permits_attempt());
    let log = std::fs::read_to_string(result.log_path).unwrap();
    assert!(log.contains("attempt_id:       attempt-one"));
}

#[test]
fn denied_and_unknown_availability_never_spawn_the_provider() {
    let root = tempfile::tempdir().unwrap();
    let config = SpawnConfig {
        executor: "cmd".into(),
        executor_args: vec!["/C".into(), "exit 0".into()],
        spec: String::new(),
        workdir: root.path().into(),
        timeout_secs: 1,
        task_id: "contract".into(),
        phase: "test".into(),
        actual_model: String::new(),
        log_dir: root.path().join("logs"),
        receipt_path: None,
        contract_provenance: None,
    };
    let blocked = [
        crate::availability::Availability::Denied { evidence: vec![] },
        crate::availability::Availability::Unknown { evidence: vec![] },
        crate::availability::Availability::Missing { evidence: vec![] },
    ];
    for availability in blocked {
        let (result, evidence) =
            spawn_executor_with_availability(&config, None, Some(availability.clone())).unwrap();
        assert_eq!(result.terminal_state, TerminalState::Unavailable);
        assert_eq!(evidence.provider_started, Some(false));
        assert_eq!(evidence.availability, availability);
    }
}

#[test]
fn prompt_lease_retains_ownership_until_confirmed_release() {
    let root = tempfile::tempdir().unwrap();
    let prompt = root.path().join("prompt.md");
    std::fs::write(&prompt, "prompt").unwrap();
    let mut lease =
        acquire_prompt_writer_lease(root.path(), &prompt, None, "owner-retained").unwrap();
    let lock = lease.lock_path.clone();
    lease.retain();
    drop(lease);
    assert!(lock.exists());
    assert!(acquire_prompt_writer_lease(root.path(), &prompt, None, "owner-retry").is_err());
}

#[test]
fn validated_receipt_snapshot_preserves_exact_bytes_and_digest() {
    let root = tempfile::tempdir().unwrap();
    let receipt = root.path().join("receipt.md");
    let bytes = b"validated receipt\n";
    std::fs::write(&receipt, bytes).unwrap();
    let prepared = PreparedReceipt {
        path: receipt,
        lock_path: root.path().join("lease"),
        release_on_drop: false,
    };
    let snapshot = validated_receipt_snapshot(&prepared, 1024)
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.bytes, bytes);
    assert_eq!(snapshot.sha256, format!("{:x}", Sha256::digest(bytes)));
}

#[test]
fn receipt_snapshot_limit_accepts_default_and_valid_integer_bounds_only() {
    assert_eq!(
        parse_receipt_snapshot_limit_value(&serde_json::json!({})).unwrap(),
        1_048_576
    );
    assert_eq!(
        parse_receipt_snapshot_limit_value(&serde_json::json!({"receiptSnapshotMaxBytes": 1}))
            .unwrap(),
        1
    );
    assert_eq!(
        parse_receipt_snapshot_limit_value(
            &serde_json::json!({"receiptSnapshotMaxBytes": 16_777_216})
        )
        .unwrap(),
        16_777_216
    );
    for invalid in [
        "0",
        "-1",
        "1.5",
        "18446744073709551616",
        "16777217",
        "null",
        "\"1\"",
    ] {
        let parsed: serde_json::Value =
            serde_json::from_str(&format!("{{\"receiptSnapshotMaxBytes\":{invalid}}}")).unwrap();
        assert!(
            parse_receipt_snapshot_limit_value(&parsed).is_err(),
            "accepted {invalid}"
        );
    }
    assert!(serde_json::from_str::<serde_json::Value>("{").is_err());
}

#[test]
fn receipt_snapshot_enforces_exact_cap_and_rejects_growth_past_cap() {
    let root = tempfile::tempdir().unwrap();
    let receipt = root.path().join("receipt.md");
    let prepared = PreparedReceipt {
        path: receipt.clone(),
        lock_path: root.path().join("lease"),
        release_on_drop: false,
    };
    std::fs::write(&receipt, b"1234").unwrap();
    let exact = validated_receipt_snapshot(&prepared, 4).unwrap().unwrap();
    assert_eq!(exact.bytes, b"1234");
    std::fs::write(&receipt, b"12345").unwrap();
    assert!(validated_receipt_snapshot(&prepared, 4).is_err());
    assert!(reject_oversized_existing_receipt(&prepared, 4).is_err());
}

#[test]
fn readiness_probe_success_is_quick_and_timeout_bounds_child_and_inherited_pipes() {
    #[cfg(windows)]
    let quick = {
        let mut command = Command::new("cmd");
        command.args(["/C", "echo probe-ok"]);
        command
    };
    #[cfg(not(windows))]
    let quick = {
        let mut command = Command::new("sh");
        command.args(["-c", "printf probe-ok"]);
        command
    };
    // A successful probe returns when the child exits, not when the timeout expires.
    // The timeout is generous so a slow spawn on a loaded machine cannot fail the test,
    // while an implementation that waited out the timeout would still exceed the bound.
    let started = Instant::now();
    assert!(bounded_probe_command(quick, Duration::from_secs(10))
        .unwrap()
        .starts_with("probe-ok"));
    assert!(started.elapsed() < Duration::from_secs(5));

    #[cfg(windows)]
    let slow = {
        let mut command = Command::new("cmd");
        command.args(["/C", "ping -n 21 127.0.0.1 >nul"]);
        command
    };
    #[cfg(not(windows))]
    let slow = {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 20"]);
        command
    };
    // The child runs about 20 seconds. Stopping it at the 300 ms timeout must finish well
    // before it would exit by itself. Tearing down the process tree starts helper processes,
    // which takes up to several seconds on a slow Windows host, so the bound is 10 seconds.
    let started = Instant::now();
    let result = bounded_probe_command(slow, Duration::from_millis(300));
    assert!(result.unwrap_err().contains("timed out"));
    assert!(started.elapsed() < Duration::from_secs(10));

    let mut inherited = Command::new(std::env::current_exe().unwrap());
    inherited
        .args([
            "--exact",
            "dispatch::dispatch_evidence_contract::inherited_pipe_probe_fixture",
            "--nocapture",
        ])
        .env("GAL_DISPATCH_PROBE_PARENT", "1");
    let started = Instant::now();
    let inherited_result = bounded_probe_command(inherited, Duration::from_millis(300));
    assert!(
        inherited_result
            .as_ref()
            .unwrap_err()
            .contains("pipe drain timed out"),
        "inherited-pipe fixture did not reach bounded drain: {inherited_result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(7));
}

#[test]
fn inherited_pipe_probe_fixture() {
    if std::env::var_os("GAL_DISPATCH_PROBE_CHILD").is_some() {
        std::thread::sleep(Duration::from_secs(3));
    } else if std::env::var_os("GAL_DISPATCH_PROBE_PARENT").is_some() {
        let executable = std::env::current_exe().unwrap();
        let mut child = Command::new(executable)
            .args([
                "--exact",
                "dispatch::dispatch_evidence_contract::inherited_pipe_probe_fixture",
                "--nocapture",
            ])
            .env("GAL_DISPATCH_PROBE_CHILD", "1")
            .spawn()
            .unwrap();
        std::thread::spawn(move || child.wait());
    }
}

#[test]
fn attempt_tokens_are_distinct_in_started_and_final_logs() {
    let root = tempfile::tempdir().unwrap();
    let workdir = root.path();
    #[cfg(windows)]
    let (executor, executor_args) = ("cmd", vec!["/C".into(), "exit 0".into()]);
    #[cfg(not(windows))]
    let (executor, executor_args) = ("sh", vec!["-c".into(), "exit 0".into()]);
    let config = SpawnConfig {
        executor: executor.into(),
        executor_args,
        spec: String::new(),
        workdir: workdir.into(),
        timeout_secs: 5,
        task_id: "contract".into(),
        phase: "test".into(),
        actual_model: String::new(),
        log_dir: workdir.join("logs"),
        receipt_path: None,
        contract_provenance: None,
    };
    let (first, first_evidence) = spawn_executor_with_context(
        &config,
        Some(&AttemptContext {
            attempt_token: Some("attempt-alpha".into()),
            canonical_prompt: None,
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        }),
    )
    .unwrap();
    let (second, second_evidence) = spawn_executor_with_context(
        &config,
        Some(&AttemptContext {
            attempt_token: Some("attempt-beta".into()),
            canonical_prompt: None,
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        }),
    )
    .unwrap();
    assert_ne!(first.log_path, second.log_path);
    for (path, token, evidence) in [
        (first.log_path, "attempt-alpha", first_evidence),
        (second.log_path, "attempt-beta", second_evidence),
    ] {
        let log = std::fs::read_to_string(path).unwrap();
        assert!(log.contains(&format!("attempt_id:       {token}")));
        assert_eq!(evidence.provider_started, Some(true));
    }
}

#[test]
fn process_ownership_reports_dead_for_exited_child_and_not_dead_for_self() {
    let self_pid = std::process::id();
    let birth = process_birth_identity(self_pid);
    let own = process_ownership(self_pid, birth.as_deref());
    assert_ne!(own, ProcessOwnership::Dead);

    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit 0"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let child_pid = child.id();
    let _ = child.wait().unwrap();
    assert_eq!(process_ownership(child_pid, None), ProcessOwnership::Dead);
}

#[test]
fn parse_routed_token_and_rewrite_started_log() {
    assert_eq!(
        parse_routed_token("8180-1796629794626643000"),
        Some((8180, 1796629794626643000))
    );
    assert_eq!(parse_routed_token("0-123"), None);
    assert_eq!(parse_routed_token("host_123_456"), None);
    assert_eq!(parse_routed_token("123-456-789"), None);

    let log =
        "GAL-DISPATCH-LOG v1\nattempt_id:       8180-100\nterminal_state:  started\n---STDOUT---\n";
    let audit_rel = format!(
        ".dev/pipeline/scope/{}/routed-recovery/a.json",
        format!("T-{:02}", 1)
    );
    let updated = rewrite_started_log_abandoned(log, "8180-100", &audit_rel).unwrap();
    assert!(updated.contains(&format!(
            "terminal_state:  abandoned\nprior_terminal_state: started\nrouted_recovery_audit: {audit_rel}\n"
        )));
    assert!(rewrite_started_log_abandoned(&updated, "8180-100", "x").is_err());
}
