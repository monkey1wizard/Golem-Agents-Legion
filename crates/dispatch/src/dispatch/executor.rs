use super::*;

#[derive(Debug, Error)]
pub enum DispatchError {
    #[error("log directory could not be created: {0}")]
    LogDirCreate(std::io::Error),
    #[error("log file could not be written: {0}")]
    LogWrite(std::io::Error),
    #[error("receipt could not be prepared: {0}")]
    ReceiptPrepare(String),
    #[error("receipt lease cleanup failed: {0}")]
    ReceiptCleanup(String),
    #[error("receipt preparation and lease cleanup failed: {0}")]
    ReceiptPrepareCleanup(String),
    #[error("lease owner token does not match")]
    LeaseOwnerMismatch,
    #[error("lease is missing")]
    LeaseMissing,
}

/// Spawn the executor, feed the spec via stdin, enforce the timeout, and write
/// a durable executor log. Returns a `DispatchResult` — never panics.
pub fn spawn_executor(cfg: &SpawnConfig) -> Result<DispatchResult, DispatchError> {
    spawn_executor_with_context(cfg, None).map(|(result, _evidence)| result)
}

pub fn spawn_executor_with_context(
    cfg: &SpawnConfig,
    context: Option<&AttemptContext>,
) -> Result<(DispatchResult, AttemptEvidence), DispatchError> {
    spawn_executor_with_availability(cfg, context, None)
}

pub(super) fn spawn_executor_with_availability(
    cfg: &SpawnConfig,
    context: Option<&AttemptContext>,
    availability_override: Option<crate::availability::Availability>,
) -> Result<(DispatchResult, AttemptEvidence), DispatchError> {
    spawn_executor_with_availability_and_counts(cfg, context, availability_override)
        .map(|(result, evidence, _, _)| (result, evidence))
}

pub(super) fn spawn_executor_with_availability_and_counts(
    cfg: &SpawnConfig,
    context: Option<&AttemptContext>,
    availability_override: Option<crate::availability::Availability>,
) -> Result<(DispatchResult, AttemptEvidence, u64, u64), DispatchError> {
    let start = Instant::now();
    let start_ts = utc_now_iso8601();
    let is_generic_invocation =
        context.is_some_and(|context| matches!(context.invocation, InvocationKind::Generic { .. }));

    // Receipt preparation can fail closed (for example on a competing lease or
    // a link-mediated explicit path). Complete it before allocating an attempt
    // log so a pre-spawn preparation failure cannot strand a `started` marker.
    // The returned guard holds the per-receipt lease through verification.
    let owner = context
        .and_then(|c| c.attempt_token.as_deref())
        .unwrap_or("legacy");
    let mut prepared_receipt = prepare_receipt_with_owner(cfg, owner)?;
    let availability =
        availability_override.unwrap_or_else(|| resolve_executor_availability(&cfg.executor));
    let attempt_token = context
        .and_then(|c| c.attempt_token.clone())
        .unwrap_or_else(|| {
            format!(
                "{:016x}-{:016x}",
                start.elapsed().as_nanos(),
                ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed)
            )
        });
    let mut evidence = AttemptEvidence {
        provider_started: Some(false),
        availability: availability.clone(),
        receipt_snapshot: None,
        cleanup: CleanupDisposition::Unknown,
        evidence_contract: context.map_or(EvidenceContract::V1, |c| c.evidence_contract),
        attempt_id: Some(attempt_token.clone()),
        prompt_sha256: context
            .and_then(|c| c.canonical_prompt.as_ref())
            .and_then(|p| std::fs::read(p).ok())
            .map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        spec_sha256: Some(format!("{:x}", Sha256::digest(cfg.spec.as_bytes()))),
        commit: Some(git_head_full(&cfg.workdir)),
        process: None,
        ownership: OwnershipVerdict::Unknown,
        provider_session: None,
        worktree_observation: None,
    };
    let dispatch_diff_sha256 = working_tree_diff_sha256(&cfg.workdir);
    let snapshot_limit = receipt_snapshot_limit()?;
    if let Some(prepared) = prepared_receipt.as_ref() {
        reject_oversized_existing_receipt(prepared, snapshot_limit)?;
        evidence.receipt_snapshot = validated_receipt_snapshot(prepared, snapshot_limit)?;
    }

    // ── Allocate a collision-safe unique attempt path and durably write the
    // `started` marker BEFORE any availability check or process spawn. Marker
    // write failure prevents spawn — the `?` returns before the child is ever
    // launched. Every branch below reuses this same `log_path` so the eventual
    // terminal state is a rewrite of this attempt, not a second file.
    let workdir_status = if is_generic_invocation {
        None
    } else if cfg.phase == "implement" {
        worktree_status_snapshot_with_paths(&cfg.workdir)
    } else {
        worktree_status_snapshot(&cfg.workdir).map(|snapshot| (snapshot, Vec::new()))
    };
    let workdir_before_snap = workdir_status
        .as_ref()
        .map(|(snapshot, _)| snapshot.clone());
    let workdir_dirty_at_dispatch_header = if cfg.phase == "implement" {
        let value = match workdir_status.as_ref() {
            None => "unavailable".to_owned(),
            Some((_, dirty_paths)) => {
                let json = serde_json::to_string(&dirty_paths).unwrap_or_else(|_| "[]".into());
                if json.len() > 4096 {
                    "truncated".to_owned()
                } else {
                    json
                }
            }
        };
        format!("workdir_dirty_at_dispatch: {value}\n")
    } else {
        String::new()
    };
    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    if let Err(log_error) = write_started_marker_with_contract(
        &log_path,
        cfg,
        &start_ts,
        &attempt_token,
        evidence.evidence_contract,
        evidence.prompt_sha256.as_deref(),
        dispatch_diff_sha256.as_deref(),
        context.and_then(|c| c.canonical_prompt.as_deref()),
    ) {
        if let Some(prepared) = prepared_receipt.as_mut() {
            if let Err(cleanup_error) = prepared.release_checked() {
                return Err(DispatchError::ReceiptCleanup(format!(
                    "{cleanup_error}; primary started-marker failure: {log_error}"
                )));
            }
        }
        return Err(log_error);
    }
    if !workdir_dirty_at_dispatch_header.is_empty() {
        insert_log_header_before_terminal_state(&log_path, &workdir_dirty_at_dispatch_header)?;
    }
    if let Some(digest) = context.and_then(|c| c.route_digest.as_deref()) {
        insert_log_header_before_terminal_state(
            &log_path,
            &format!("route_digest:    {}\n", sanitize_header_value(digest)),
        )?;
    }
    eprintln!(
        "dispatch attempt={} log={}",
        attempt_token,
        log_path.display()
    );

    if !availability.permits_attempt() {
        let duration_ms = start.elapsed().as_millis() as u64;
        let end_ts = utc_now_iso8601();
        let mut result = DispatchResult {
            terminal_state: TerminalState::Unavailable,
            log_path: log_path.clone(),
            session_id: None,
            exit_code: None,
            duration_ms,
            stdout: String::new(),
            stderr: format!(
                "executor '{}' cannot be launched: {}",
                cfg.executor,
                availability_summary(&availability)
            ),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };
        let cleanup_error = release_receipt_into_result(&mut prepared_receipt, &mut result);
        write_log_with_cleanup_provenance(
            &log_path,
            cfg,
            LogTiming {
                start_ts: &start_ts,
                end_ts: &end_ts,
                duration_ms,
                attempt_token: &attempt_token,
            },
            &result,
            cleanup_error.as_deref(),
        )?;
        if let Some(digest) = context.and_then(|c| c.route_digest.as_deref()) {
            insert_log_header_before_terminal_state(
                &log_path,
                &format!("route_digest:    {}\n", sanitize_header_value(digest)),
            )?;
        }
        if !workdir_dirty_at_dispatch_header.is_empty() {
            insert_log_header_before_terminal_state(&log_path, &workdir_dirty_at_dispatch_header)?;
        }
        evidence.cleanup = if cleanup_error.is_some() {
            CleanupDisposition::Unknown
        } else {
            CleanupDisposition::Confirmed
        };
        return Ok((result, evidence, 0, 0));
    }

    let compare_test_audit_workdir =
        context.is_some() && matches!(cfg.phase.as_str(), "test" | "audit");
    let workdir_before_sampled_at = compare_test_audit_workdir.then(utc_now_iso8601);
    let workdir_before_changes = if compare_test_audit_workdir {
        Some(crate::run::worktree_change_set(
            &cfg.workdir,
            context.and_then(|context| context.canonical_prompt.as_deref()),
        ))
    } else {
        None
    };
    let workdir_before_digest = if cfg.phase == "implement" {
        worktree_diff_digest(&cfg.workdir, workdir_before_snap.as_deref())
    } else {
        None
    };
    let sibling_before_snaps: Vec<(PathBuf, Option<String>)> = if is_generic_invocation {
        Vec::new()
    } else {
        other_worktree_paths(&cfg.workdir)
            .iter()
            .map(|path| (path.clone(), worktree_status_snapshot(path)))
            .collect()
    };

    // `build_command` resolves Windows script shims (.cmd/.bat/.ps1) that
    // CreateProcess cannot launch directly (e.g. npm-installed `codex.cmd`).
    // `spawn_contained` places the child in a kill-on-close Job Object
    // (Windows) or a dedicated process group (Unix) before it ever executes.
    let launch_path = match &availability {
        crate::availability::Availability::Available { path, .. } => path,
        _ => unreachable!("blocked availability returned before command construction"),
    };
    let argv = attempt_argv(&cfg.executor, launch_path, &cfg.executor_args);
    let mut command = build_command(launch_path, &argv);
    if cfg.phase == "test"
        && cfg.executor != "ssh"
        && context.is_some_and(|context| {
            matches!(context.invocation, InvocationKind::Pipeline)
                && context.canonical_prompt.is_some()
        })
    {
        if let Some(prompt) = context.and_then(|context| context.canonical_prompt.as_deref()) {
            apply_routed_cargo_target_dir(&mut command, &cfg.workdir, prompt);
        }
    }
    command
        .current_dir(&cfg.workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, primary_termination) = match spawn_contained(&mut command) {
        Ok(c) => c,
        Err(e) => {
            // Availability already resolved the package. A launcher or
            // interpreter failure is an execution failure, not package absence.
            let duration_ms = start.elapsed().as_millis() as u64;
            let end_ts = utc_now_iso8601();
            let mut result = DispatchResult {
                terminal_state: TerminalState::DisconnectedPartial,
                log_path: log_path.clone(),
                session_id: None,
                exit_code: None,
                duration_ms,
                stdout: String::new(),
                stderr: format!("spawn failed: {e}"),
                usage: DispatchUsage::not_attempted(),
                quota: DispatchQuota::NotAttempted,
            };
            let cleanup_error = release_receipt_into_result(&mut prepared_receipt, &mut result);
            write_log_with_cleanup_provenance(
                &log_path,
                cfg,
                LogTiming {
                    start_ts: &start_ts,
                    end_ts: &end_ts,
                    duration_ms,
                    attempt_token: &attempt_token,
                },
                &result,
                cleanup_error.as_deref(),
            )?;
            if !workdir_dirty_at_dispatch_header.is_empty() {
                insert_log_header_before_terminal_state(
                    &log_path,
                    &workdir_dirty_at_dispatch_header,
                )?;
            }
            evidence.cleanup = if cleanup_error.is_some() {
                CleanupDisposition::Unknown
            } else {
                CleanupDisposition::Confirmed
            };
            return Ok((result, evidence, 0, 0));
        }
    };
    let process = ProcessBirthIdentity {
        pid: child.id(),
        birth: process_birth_identity(child.id()),
    };
    evidence.process = Some(process.clone());
    evidence.ownership = if process.birth.is_some() {
        OwnershipVerdict::Owned
    } else {
        OwnershipVerdict::Unknown
    };
    evidence.provider_started = Some(true);

    let child_pid = child.id();
    let timeout = Duration::from_secs(cfg.timeout_secs);
    let spec_bytes = cfg.spec.len();

    // Started BEFORE spec delivery: a child that writes output before or
    // without ever reading stdin must never be starved of drain capacity by
    // a stdin write that hasn't happened yet.
    // `wait_with_output` would lose partial output on a timeout kill, so we read
    // the pipes incrementally. `saw_output` flips on the first byte from either
    // stream — at a timeout this records only whether any output byte was
    // observed before the kill, not a cause.
    use std::io::Read;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    let saw_output = Arc::new(AtomicBool::new(false));
    let out_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let out_discarded = Arc::new(AtomicU64::new(0));
    let err_discarded = Arc::new(AtomicU64::new(0));
    let out_usage = Arc::new(Mutex::new(None::<UsageStreamDrain>));
    let err_usage = Arc::new(Mutex::new(None::<UsageStreamDrain>));
    let drain = |mut pipe: Option<Box<dyn Read + Send>>,
                 buf: Arc<Mutex<Vec<u8>>>,
                 discarded: Arc<AtomicU64>,
                 flag: Arc<AtomicBool>,
                 usage: Arc<Mutex<Option<UsageStreamDrain>>>,
                 bounded: bool| {
        std::thread::spawn(move || {
            let mut scanner = UsageStreamScanner::new(16 * 1024 * 1024);
            if let Some(ref mut p) = pipe {
                let mut chunk = [0u8; 4096];
                loop {
                    let n = match p.read(&mut chunk) {
                        Ok(n) => n,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => {
                            scanner.issue("partial", "stream-read-error");
                            scanner.result.read_error = Some(error.to_string());
                            break;
                        }
                    };
                    if n == 0 {
                        break;
                    }
                    scanner.push(&chunk[..n]);
                    flag.store(true, Ordering::SeqCst);
                    if let Ok(mut b) = buf.lock() {
                        let cap = if bounded {
                            16 * 1024 * 1024
                        } else {
                            usize::MAX
                        };
                        let stored = n.min(cap.saturating_sub(b.len()));
                        b.extend_from_slice(&chunk[..stored]);
                        if stored < n {
                            discarded.fetch_add((n - stored) as u64, Ordering::Relaxed);
                        }
                    }
                }
            }
            if let Ok(mut result) = usage.lock() {
                *result = Some(scanner.finish());
            }
        })
    };
    let stdout_pipe: Option<Box<dyn Read + Send>> = child
        .stdout
        .take()
        .map(|s| Box::new(s) as Box<dyn Read + Send>);
    let stderr_pipe: Option<Box<dyn Read + Send>> = child
        .stderr
        .take()
        .map(|s| Box::new(s) as Box<dyn Read + Send>);
    let h_out = drain(
        stdout_pipe,
        Arc::clone(&out_buf),
        Arc::clone(&out_discarded),
        Arc::clone(&saw_output),
        Arc::clone(&out_usage),
        is_generic_invocation,
    );
    let h_err = drain(
        stderr_pipe,
        Arc::clone(&err_buf),
        Arc::clone(&err_discarded),
        Arc::clone(&saw_output),
        Arc::clone(&err_usage),
        is_generic_invocation,
    );

    // A large spec can fill the OS pipe buffer before a child that buffers
    // its own output first (or never reads stdin at all) drains it — a
    // synchronous `write_all` here would then block the timeout clock
    // itself. The writer runs independently and reports its own outcome over
    // a one-shot channel; nothing on the main path ever joins it before
    // timeout cleanup completes (see the timeout branch below).
    let (stdin_tx, stdin_rx) = mpsc::channel::<StdinDelivery>();
    let spec_data = cfg.spec.clone().into_bytes();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let result = stdin.write_all(&spec_data);
            let _ = stdin_tx.send(if result.is_ok() {
                StdinDelivery::Complete
            } else {
                StdinDelivery::Failed
            });
        });
    } else {
        let _ = stdin_tx.send(StdinDelivery::Failed);
    }

    let (tx, rx) = mpsc::channel::<std::io::Result<std::process::ExitStatus>>();
    std::thread::spawn(move || {
        let status = child.wait();
        let _ = tx.send(status);
    });

    let collect = |buf: &Arc<Mutex<Vec<u8>>>| {
        buf.lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    };

    // Set only on paths where the process did not exit on its own. Terminal state is decided
    // by the arms below and is never changed by usage collection.
    let mut usage_partial: Option<String> = None;
    let (terminal_state, exit_code, stdout_str, stderr_str) = match rx.recv_timeout(timeout) {
        Ok(Ok(status)) => {
            let _ = h_out.join();
            let _ = h_err.join();
            let code = status.code();
            let out = collect(&out_buf);
            let mut err = collect(&err_buf);
            let mut state = if status.success() {
                match &prepared_receipt {
                    None => TerminalState::Completed,
                    Some(prepared) => {
                        if prepared.verify() {
                            TerminalState::Completed
                        } else {
                            TerminalState::NoReceipt
                        }
                    }
                }
            } else {
                TerminalState::DisconnectedPartial
            };
            if status.success() {
                let workdir_after_snap = if is_generic_invocation {
                    None
                } else {
                    worktree_status_snapshot(&cfg.workdir)
                };
                let workdir_after_sampled_at = compare_test_audit_workdir.then(utc_now_iso8601);
                let workdir_after_changes = if compare_test_audit_workdir {
                    Some(crate::run::worktree_change_set(
                        &cfg.workdir,
                        context.and_then(|context| context.canonical_prompt.as_deref()),
                    ))
                } else {
                    None
                };
                let workdir_after_digest = if cfg.phase == "implement" {
                    worktree_diff_digest(&cfg.workdir, workdir_after_snap.as_deref())
                } else {
                    None
                };
                let mut changed_siblings = Vec::new();
                let mut unmeasurable_siblings = Vec::new();
                for (path, before_snap) in &sibling_before_snaps {
                    let after_snap = worktree_status_snapshot(path);
                    match (before_snap, &after_snap) {
                        (Some(before), Some(after)) => {
                            if before != after {
                                changed_siblings.push((
                                    path.clone(),
                                    before.clone(),
                                    after.clone(),
                                ));
                            }
                        }
                        _ => {
                            unmeasurable_siblings.push(path.clone());
                        }
                    }
                }

                let assigned_unmeasurable = workdir_before_snap.is_none()
                    || workdir_after_snap.is_none()
                    || (cfg.phase == "implement"
                        && (workdir_before_digest.is_none() || workdir_after_digest.is_none()));

                // Evidence rule: fires if any sibling changed, either assigned-workdir read is unmeasurable,
                // or any sibling snapshot is unmeasurable.
                if !is_generic_invocation
                    && (!changed_siblings.is_empty()
                        || assigned_unmeasurable
                        || !unmeasurable_siblings.is_empty())
                {
                    let mut evidence = String::new();
                    let mut truncated = false;
                    const TRUNCATION_MARKER: &str =
                        "worktree containment evidence: ... truncated (byte budget reached)\n";

                    if assigned_unmeasurable {
                        let workdir_line = format!(
                            "worktree containment evidence: assigned workdir {}: unavailable\n",
                            cfg.workdir.display()
                        );
                        if evidence.len() + workdir_line.len() + TRUNCATION_MARKER.len()
                            <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                        {
                            evidence.push_str(&workdir_line);
                        } else {
                            truncated = true;
                        }
                    } else {
                        let workdir_header = format!(
                            "worktree containment evidence: assigned workdir {}:\n",
                            cfg.workdir.display()
                        );
                        if evidence.len() + workdir_header.len() + TRUNCATION_MARKER.len()
                            <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                        {
                            evidence.push_str(&workdir_header);
                            let (diff_lines, diff_truncated) = snapshot_line_diff(
                                workdir_before_snap.as_deref().unwrap_or(""),
                                workdir_after_snap.as_deref().unwrap_or(""),
                                SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE,
                            );
                            for diff in diff_lines {
                                let line = format!("  {diff}\n");
                                if evidence.len() + line.len() + TRUNCATION_MARKER.len()
                                    > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    truncated = true;
                                    break;
                                }
                                evidence.push_str(&line);
                            }
                            if diff_truncated && !truncated {
                                if evidence.len() + TRUNCATION_MARKER.len()
                                    <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    evidence.push_str(TRUNCATION_MARKER);
                                } else {
                                    truncated = true;
                                }
                            }
                        } else {
                            truncated = true;
                        }
                    }

                    if !truncated {
                        for path in &unmeasurable_siblings {
                            let line = format!(
                                "worktree containment evidence: sibling worktree {}: unmeasurable\n",
                                path.display()
                            );
                            if evidence.len() + line.len() + TRUNCATION_MARKER.len()
                                > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                            {
                                truncated = true;
                                break;
                            }
                            evidence.push_str(&line);
                        }
                    }

                    if !truncated {
                        for (path, before, after) in &changed_siblings {
                            let sibling_header = format!(
                                "worktree containment evidence: sibling worktree {}:\n",
                                path.display()
                            );
                            if evidence.len() + sibling_header.len() + TRUNCATION_MARKER.len()
                                > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                            {
                                truncated = true;
                                break;
                            }
                            evidence.push_str(&sibling_header);

                            let (diff_lines, diff_truncated) = snapshot_line_diff(
                                before,
                                after,
                                SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE,
                            );
                            for diff in diff_lines {
                                let line = format!("  {diff}\n");
                                if evidence.len() + line.len() + TRUNCATION_MARKER.len()
                                    > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    truncated = true;
                                    break;
                                }
                                evidence.push_str(&line);
                            }
                            if diff_truncated && !truncated {
                                if evidence.len() + TRUNCATION_MARKER.len()
                                    <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    evidence.push_str(TRUNCATION_MARKER);
                                } else {
                                    truncated = true;
                                }
                            }
                            if truncated {
                                break;
                            }
                        }
                    }

                    if truncated {
                        evidence.push_str(TRUNCATION_MARKER);
                    }

                    if !err.is_empty() && !err.ends_with('\n') {
                        err.push('\n');
                    }
                    err.push_str(&evidence);
                }

                let workdir_unchanged = match (
                    &workdir_before_snap,
                    &workdir_after_snap,
                    &workdir_before_digest,
                    &workdir_after_digest,
                ) {
                    (Some(before_snap), Some(after_snap), Some(before_dig), Some(after_dig)) => {
                        before_snap == after_snap && before_dig == after_dig
                    }
                    _ => false,
                };
                if workdir_unchanged
                    && state == TerminalState::Completed
                    && cfg.phase == "implement"
                {
                    state = TerminalState::NoWriteback;
                }
                if state == TerminalState::Completed && compare_test_audit_workdir {
                    let receipt_is_valid = prepared_receipt.as_ref().is_some_and(|prepared| {
                        validated_receipt_snapshot(prepared, snapshot_limit)
                            .ok()
                            .flatten()
                            .is_some()
                    });
                    if receipt_is_valid {
                        let sampled_before = workdir_before_sampled_at
                            .clone()
                            .unwrap_or_else(utc_now_iso8601);
                        let sampled_after = workdir_after_sampled_at
                            .clone()
                            .unwrap_or_else(utc_now_iso8601);
                        let before = workdir_before_changes.as_ref().and_then(Option::as_ref);
                        let after = workdir_after_changes.as_ref().and_then(Option::as_ref);
                        let (status, before_paths_sha256, after_paths_sha256, changed_paths) =
                            match (before, after) {
                                (Some(before), Some(after)) => {
                                    let before_json =
                                        serde_json::to_vec(&before.iter().collect::<Vec<_>>())
                                            .unwrap_or_default();
                                    let after_json =
                                        serde_json::to_vec(&after.iter().collect::<Vec<_>>())
                                            .unwrap_or_default();
                                    let changed = before
                                        .symmetric_difference(after)
                                        .cloned()
                                        .collect::<Vec<_>>();
                                    if changed.is_empty() {
                                        (
                                            WorktreeObservationStatus::Unchanged,
                                            Some(format!("{:x}", Sha256::digest(before_json))),
                                            Some(format!("{:x}", Sha256::digest(after_json))),
                                            None,
                                        )
                                    } else {
                                        (
                                            WorktreeObservationStatus::ObservedChange,
                                            Some(format!("{:x}", Sha256::digest(before_json))),
                                            Some(format!("{:x}", Sha256::digest(after_json))),
                                            Some(changed),
                                        )
                                    }
                                }
                                _ => (WorktreeObservationStatus::Unavailable, None, None, None),
                            };
                        evidence.worktree_observation = Some(WorktreeObservation {
                            status,
                            sampled_before,
                            sampled_after,
                            before_paths_sha256,
                            after_paths_sha256,
                            changed_paths,
                        });
                    }
                    let change_evidence = match (
                        workdir_before_changes.as_ref().and_then(Option::as_ref),
                        workdir_after_changes.as_ref().and_then(Option::as_ref),
                    ) {
                        (Some(before), Some(after)) if before == after => None,
                        (Some(before), Some(after)) => {
                            let changed: std::collections::BTreeSet<_> =
                                before.symmetric_difference(after).collect();
                            Some(
                                changed
                                    .into_iter()
                                    .map(|path| path.as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )
                        }
                        _ => Some("unavailable".to_owned()),
                    };
                    if let Some(changed) = change_evidence {
                        state = TerminalState::WorkdirChanged;
                        if !err.is_empty() && !err.ends_with('\n') {
                            err.push('\n');
                        }
                        err.push_str("workdir-changed paths:\n");
                        if changed.is_empty() {
                            err.push_str("unavailable\n");
                        } else {
                            err.push_str(&changed);
                            err.push('\n');
                        }
                        if cfg.phase == "test" {
                            if let Some(prompt) = context
                                .filter(|c| matches!(c.invocation, InvocationKind::Pipeline))
                                .and_then(|c| c.canonical_prompt.as_deref())
                            {
                                if let Some(filename) = prompt.file_name().and_then(|s| s.to_str())
                                {
                                    let slug = filename
                                        .strip_suffix(".prompt.md")
                                        .or_else(|| filename.strip_suffix(".md"))
                                        .unwrap_or(filename);
                                    let safe = |s: &str| {
                                        !s.is_empty()
                                            && s != "."
                                            && s != ".."
                                            && !s
                                                .chars()
                                                .any(|c| c == '/' || c == '\\' || c.is_control())
                                    };
                                    if safe(slug) && safe(&cfg.task_id) {
                                        err.push_str(&format!(
                                            "suggested probe path: .dev/pipeline/{slug}/{}/red-proof/\n",
                                            cfg.task_id
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            (state, code, out, err)
        }
        Ok(Err(e)) => {
            retain_receipt_lease(&mut prepared_receipt);
            usage_partial = Some("wait failed before the process exited".to_owned());
            (
                TerminalState::DisconnectedPartial,
                None,
                collect(&out_buf),
                format!("wait error: {e}"),
            )
        }
        Err(_timeout) => {
            // Bounded timeout cleanup: fire primary termination (Windows Job
            // Object / Unix process-group kill from spawn-time containment),
            // then wait only
            // through fixed grace periods on the existing wait channel — never
            // indefinitely. Drains are joined only after exit is confirmed;
            // if cleanup cannot be confirmed even after the Windows-only
            // `taskkill /F /T` fallback, return `DisconnectedPartial` with
            // `cleanup-unconfirmed` and leave the drain threads unjoined
            // rather than risk blocking on a child that never truly exited.
            primary_termination.terminate(child_pid);
            let confirmed = match rx.recv_timeout(CLEANUP_GRACE_PERIOD) {
                Ok(Ok(_)) => true,
                Ok(Err(_)) => false,
                Err(_) => {
                    #[cfg(target_os = "windows")]
                    {
                        kill_process_tree(child_pid); // taskkill /F /T fallback
                        matches!(rx.recv_timeout(CLEANUP_GRACE_PERIOD), Ok(Ok(_)))
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        false
                    }
                }
            };

            // Non-blocking: the writer either already reported back (child
            // exit typically breaks its pipe promptly) or hasn't yet — either
            // way we never wait for it here, per the nonblocking-delivery
            // contract (timeout cleanup never joins/waits on the writer).
            let stdin_delivery = stdin_rx.try_recv().unwrap_or(StdinDelivery::Pending);

            if confirmed {
                let _ = h_out.join();
                let _ = h_err.join();
                let saw = saw_output.load(Ordering::SeqCst);
                // Observation-only: state what was actually seen (output
                // bytes, stdin-delivery status, spec size) and nothing else —
                // never infer a cause (e.g. an interactive prompt or a hang)
                // the evidence available here cannot actually establish.
                let output_observation = if saw {
                    "output observed before kill"
                } else {
                    "no output observed before kill"
                };
                let reason = format!(
                    "killed after {}s timeout; {output_observation}; stdin_delivery={}; spec_bytes={spec_bytes}",
                    cfg.timeout_secs,
                    stdin_delivery.as_str()
                );
                usage_partial = Some(format!("killed after {}s timeout", cfg.timeout_secs));
                (classify_timeout(saw), None, collect(&out_buf), reason)
            } else {
                retain_receipt_lease(&mut prepared_receipt);
                usage_partial = Some("cleanup unconfirmed after timeout".to_owned());
                (
                    TerminalState::DisconnectedPartial,
                    None,
                    collect(&out_buf),
                    format!(
                        "cleanup-unconfirmed: process did not exit after primary termination \
                         and grace-period fallback; stdin_delivery={}; spec_bytes={spec_bytes}",
                        stdin_delivery.as_str()
                    ),
                )
            }
        }
    };

    let (terminal_state, exit_code, stdout_str, stderr_str) =
        (terminal_state, exit_code, stdout_str, stderr_str);
    let duration_ms = start.elapsed().as_millis() as u64;
    let end_ts = utc_now_iso8601();

    let session_id = extract_session_id_generic(&stdout_str);
    evidence.provider_session = session_id
        .as_ref()
        .map(|session_id| ProviderSessionProvenance {
            provider: cfg.executor.clone(),
            session_id: session_id.clone(),
        });
    let captured = out_usage.lock().ok().and_then(|value| value.clone());
    let stderr_captured = err_usage.lock().ok().and_then(|value| value.clone());
    let use_events = (captured.is_some()
        && (out_discarded.load(Ordering::Relaxed) > 0 || stdout_str.len() > 16 * 1024 * 1024))
        || stderr_captured
            .as_ref()
            .is_some_and(|value| !value.usage_events.is_empty());
    let mut event_budget_exceeded = false;
    let usage_text = use_events.then(|| {
        let mut text = String::new();
        for event in captured
            .iter()
            .chain(stderr_captured.iter())
            .flat_map(|value| &value.usage_events)
        {
            if text.len().saturating_add(event.len() + 1) > 16 * 1024 * 1024 {
                event_budget_exceeded = true;
                break;
            }
            text.push_str(event);
            text.push('\n');
        }
        text
    });
    let mut usage = collect_dispatch_usage(
        &cfg.executor,
        usage_text.as_deref().unwrap_or(&stdout_str),
        usage_partial,
        start.elapsed(),
    );
    if let Some(captured) = captured {
        usage.stdout_source = Some(StreamDiagnostics::from(&captured));
        usage.completeness = captured.completeness;
        usage.reasons = captured.reasons;
    }
    if let Some(captured) = stderr_captured {
        usage.stderr_source = Some(StreamDiagnostics::from(&captured));
        if captured.completeness != "complete" {
            usage.completeness = captured.completeness;
            usage.reasons.extend(captured.reasons);
        }
    }
    if event_budget_exceeded {
        usage.completeness = "partial".into();
        usage.reasons.push("event-budget-exceeded".into());
    }
    let quota = collect_dispatch_quota(&cfg.executor, &stdout_str, launch_path, &cfg.workdir);

    let mut result = DispatchResult {
        terminal_state,
        log_path: log_path.clone(),
        session_id,
        exit_code,
        duration_ms,
        stdout: stdout_str,
        stderr: stderr_str,
        usage,
        quota,
    };
    let stdout_discarded = out_discarded.load(Ordering::Relaxed);
    let stderr_discarded = err_discarded.load(Ordering::Relaxed);
    if let Some(prepared) = prepared_receipt.as_ref() {
        evidence.receipt_snapshot = validated_receipt_snapshot(prepared, snapshot_limit)
            .ok()
            .flatten();
        if evidence.receipt_snapshot.is_none() && prepared.verify() {
            result.terminal_state = TerminalState::NoReceipt;
            if !result.stderr.is_empty() {
                result.stderr.push('\n');
            }
            result
                .stderr
                .push_str("receipt snapshot could not be validated within the configured limit");
        }
    }
    let red_proof_scope = context
        .filter(|context| matches!(context.invocation, InvocationKind::Pipeline))
        .and_then(|context| context.canonical_prompt.as_deref())
        .and_then(crate::run::red_proof_scope);
    let mut red_proof_failed = false;
    if cfg.phase == "test" && cfg.executor != "ssh" {
        if let Some(scope) = red_proof_scope {
            let cleanup = if result.stderr.contains("cleanup-unconfirmed")
                || result.stderr.starts_with("wait error:")
            {
                Err(format!("{}: writer state unknown", cfg.workdir.display()))
            } else {
                crate::run::remove_red_proof_worktrees(&cfg.workdir, scope, &cfg.task_id)
                    .map(|_| ())
            };
            if let Err(error) = cleanup {
                let message = format!("red-proof cleanup failed: {error}");
                eprintln!("{message}");
                if !result.stderr.is_empty() {
                    result.stderr.push('\n');
                }
                result.stderr.push_str(&message);
                result.terminal_state = TerminalState::DisconnectedPartial;
                retain_receipt_lease(&mut prepared_receipt);
                red_proof_failed = true;
            }
        }
    }
    let cleanup_error = release_receipt_into_result(&mut prepared_receipt, &mut result);

    // Terminal rewrite of the SAME attempt path allocated before spawn. If this
    // write fails, the file is left holding the `started` marker written above —
    // intentional residue evidencing an unterminated attempt (never panic, never
    // delete).
    let timing = LogTiming {
        start_ts: &start_ts,
        end_ts: &end_ts,
        duration_ms,
        attempt_token: &attempt_token,
    };
    if evidence.evidence_contract == EvidenceContract::V2 {
        let header = format!(
            "{}evidence_contract: v2\nplan_scope: {}\nprompt_sha256: {}\nspec_sha256: {}\ncommit: {}\ndiff_sha256: {}\nreceipt_sha256: {}\n",
            workdir_dirty_at_dispatch_header,
            context
                .and_then(|c| c.canonical_prompt.as_ref())
                .map(|p| sanitize_header_value(&p.to_string_lossy()))
                .or_else(|| cfg
                    .contract_provenance
                    .as_ref()
                    .map(|p| sanitize_header_value(&p.path.to_string_lossy())))
                .unwrap_or_else(|| "unknown".into()),
            evidence.prompt_sha256.as_deref().unwrap_or("unknown"),
            evidence.spec_sha256.as_deref().unwrap_or("unknown"),
            evidence.commit.as_deref().unwrap_or("unknown"),
            dispatch_diff_sha256.as_deref().unwrap_or("unknown"),
            evidence
                .receipt_snapshot
                .as_ref()
                .map(|r| r.sha256.as_str())
                .unwrap_or("none"),
        );
        write_log_with_attempt_and_replace_headers(
            &log_path,
            cfg,
            timing,
            &result,
            &header,
            |tmp, dst| std::fs::rename(tmp, dst),
        )?;
        if let Some(error) = cleanup_error.as_deref() {
            return Err(DispatchError::ReceiptCleanup(format!(
                "{error}; terminal log written with cleanup failure provenance"
            )));
        }
    } else {
        if workdir_dirty_at_dispatch_header.is_empty() {
            write_log_with_cleanup_provenance(
                &log_path,
                cfg,
                timing,
                &result,
                cleanup_error.as_deref(),
            )?;
        } else {
            if let Err(log_error) = write_log_with_attempt_and_replace_headers(
                &log_path,
                cfg,
                timing,
                &result,
                &workdir_dirty_at_dispatch_header,
                |tmp, dst| std::fs::rename(tmp, dst),
            ) {
                if let Some(cleanup_error) = cleanup_error.as_deref() {
                    return Err(DispatchError::ReceiptCleanup(format!(
                        "{cleanup_error}; terminal log write also failed: {log_error}"
                    )));
                }
                return Err(log_error);
            }
            if let Some(error) = cleanup_error.as_deref() {
                return Err(DispatchError::ReceiptCleanup(format!(
                    "{error}; terminal log written with cleanup failure provenance"
                )));
            }
        }
    }
    if let Some(digest) = context.and_then(|c| c.route_digest.as_deref()) {
        insert_log_header_before_terminal_state(
            &log_path,
            &format!("route_digest:    {}\n", sanitize_header_value(digest)),
        )?;
    }
    evidence.cleanup = if red_proof_failed
        || result.stderr.contains("cleanup-unconfirmed")
        || result.stderr.starts_with("wait error:")
    {
        CleanupDisposition::Retained
    } else {
        CleanupDisposition::Confirmed
    };
    Ok((result, evidence, stdout_discarded, stderr_discarded))
}

/// Query git for all other active worktree paths belonging to the repository at
/// `workdir`, excluding `workdir` itself. Returns an empty `Vec` on any failure
/// (e.g. `git` unavailable, `workdir` is not a git repository).
pub(super) fn other_worktree_paths(workdir: &Path) -> Vec<PathBuf> {
    let canonical_workdir = match workdir.canonicalize() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };

    let output = match Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(workdir)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut other_paths = Vec::new();

    for line in stdout.lines() {
        if let Some(path_str) = line.strip_prefix("worktree ") {
            let path = PathBuf::from(path_str.trim());
            match path.canonicalize() {
                Ok(canonical_path) => {
                    if canonical_path != canonical_workdir {
                        other_paths.push(canonical_path);
                    }
                }
                Err(_) => {
                    other_paths.push(path);
                }
            }
        }
    }

    other_paths
}

/// Capture a porcelain status snapshot for the worktree at `path`.
/// Returns `Some(trimmed stdout)` on success (an empty string means clean),
/// or `None` on any failure (not a git repo, `git` unavailable).
pub(super) fn worktree_status_snapshot(path: &Path) -> Option<String> {
    Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(path)
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
}

/// Capture the legacy porcelain snapshot and its paths before trimming can
/// remove the first status-column space from the first record.
pub(super) fn worktree_status_snapshot_with_paths(path: &Path) -> Option<(String, Vec<String>)> {
    Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(path)
        .output()
        .ok()
        .and_then(|output| {
            if !output.status.success() {
                return None;
            }

            let raw = String::from_utf8_lossy(&output.stdout);
            let snapshot = raw.trim().to_string();
            let paths = raw
                .lines()
                .filter_map(|line| line.get(3..))
                .map(|path| path.trim_matches('"').replace('\\', "/"))
                .filter(|path| !path.starts_with(".dev/pipeline/"))
                .collect();
            Some((snapshot, paths))
        })
}

pub(super) fn insert_log_header_before_terminal_state(
    path: &Path,
    header: &str,
) -> Result<(), DispatchError> {
    let content = std::fs::read_to_string(path).map_err(DispatchError::LogWrite)?;
    let terminal_line = content
        .lines()
        .find(|line| line.starts_with("terminal_state:"))
        .ok_or_else(|| {
            DispatchError::LogWrite(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "dispatch log is missing terminal_state",
            ))
        })?;
    let updated = content.replacen(terminal_line, &format!("{header}{terminal_line}\n"), 1);
    if updated == content {
        return Err(DispatchError::LogWrite(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "dispatch log header could not be inserted",
        )));
    }
    std::fs::write(path, updated).map_err(DispatchError::LogWrite)
}

/// Capture a classification-only content digest of tracked and untracked file changes in `path`.
/// Feeds `git diff HEAD` stdout bytes directly to SHA-256 without decoding, followed by
/// untracked file contents extracted from `snapshot` (`??` lines) using the separator discipline
/// of path bytes, a discriminant byte ([1] for Ok content, [0] for NotFound, [2] for other read error
/// followed by error message bytes), and a terminator [0].
/// Returns `Some(hex_digest)` on success, or `None` on any failure or non-zero exit (unmeasurable).
pub(super) fn worktree_diff_digest(path: &Path, snapshot: Option<&str>) -> Option<String> {
    let output = Command::new("git")
        .args(["diff", "HEAD"])
        .current_dir(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let mut hasher = Sha256::new();
    hasher.update(&output.stdout);

    if let Some(snap) = snapshot {
        for line in snap.lines() {
            if let Some(rel_path) = line.strip_prefix("?? ") {
                hasher.update(rel_path.as_bytes());
                match std::fs::read(path.join(rel_path)) {
                    Ok(bytes) => {
                        hasher.update([1]);
                        hasher.update(bytes);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        hasher.update([0]);
                    }
                    Err(error) => {
                        hasher.update([2]);
                        hasher.update(error.to_string().as_bytes());
                    }
                }
                hasher.update([0]);
            }
        }
    }

    Some(format!("{:x}", hasher.finalize()))
}

/// Compute line differences between before and after status snapshots.
/// Returns lines only in `before` (prefixed `-`) and lines only in `after` (prefixed `+`),
/// bounded by `max_lines`, along with a boolean indicating if truncation occurred.
pub(super) fn snapshot_line_diff(
    before: &str,
    after: &str,
    max_lines: usize,
) -> (Vec<String>, bool) {
    let before_lines: Vec<&str> = before.lines().filter(|l| !l.trim().is_empty()).collect();
    let after_lines: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut diff = Vec::new();

    for line in &before_lines {
        if !after_lines.contains(line) {
            diff.push(format!("-{line}"));
            if diff.len() >= max_lines {
                return (diff, true);
            }
        }
    }

    for line in &after_lines {
        if !before_lines.contains(line) {
            diff.push(format!("+{line}"));
            if diff.len() >= max_lines {
                return (diff, true);
            }
        }
    }

    (diff, false)
}

/// Classify a timeout by whether the executor produced any output before the
/// kill. `TimeoutNoOutput` (zero output) and `TimeoutMidrun` (some output)
/// are compatibility state tokens only — neither implies a cause (an
/// interactive prompt, a hang, or otherwise); the evidence available here is
/// limited to observed output bytes, not the executor's internal state.
pub(super) fn classify_timeout(saw_output: bool) -> TerminalState {
    if saw_output {
        TerminalState::TimeoutMidrun
    } else {
        TerminalState::TimeoutNoOutput
    }
}
