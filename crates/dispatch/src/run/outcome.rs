use super::*;

/// Result of an in-process dispatch run.
pub struct DispatchOutcome {
    /// Process exit code: 0 completed, 1 ran/unconfirmed, 2 degraded/unavailable.
    pub exit_code: u8,
    pub terminal_state: Option<TerminalState>,
    pub session_id: Option<String>,
    pub log_path: Option<PathBuf>,
    /// Machine-readable reason token, mirroring the `reason=` field of the
    /// `Dispatch:` marker line, so an in-process caller can classify a degrade or
    /// remote post-processing outcome without parsing stdout. `None` on a clean
    /// completed run. The remote branch sets `remote-receipt-fetch-failed` when a
    /// remote receipt-fetch fails (distinct from a genuinely missing/empty remote
    /// receipt, which stays `NoReceipt` with no reason); every degrade path carries
    /// its marker reason here (e.g. `remote-guard-failed`, `remote-cliflag-unsupported`).
    pub reason: Option<String>,
    pub evidence: AttemptEvidence,
    /// Quota of the account the attempt ran under, as read at its return. `NotAttempted` when no
    /// process was launched, so no account was read.
    pub quota: DispatchQuota,
    pub usage: crate::dispatch::DispatchUsage,
}

pub(super) enum BoundedCommandOutput {
    Completed {
        success: bool,
        stdout: Vec<u8>,
        stdout_overflowed: bool,
        stdout_read_failed: bool,
    },
    TimedOut {
        cleanup_confirmed: bool,
    },
    Failed {
        cleanup_confirmed: bool,
    },
    SpawnFailed,
}

#[derive(Default)]
pub(super) struct CappedDrain {
    pub(super) bytes: Vec<u8>,
    pub(super) overflowed: bool,
    pub(super) read_failed: bool,
}

pub(super) fn drain_capped<R: std::io::Read>(mut reader: R, limit: usize) -> CappedDrain {
    let mut drained = CappedDrain {
        bytes: Vec::with_capacity(limit.min(8192)),
        overflowed: false,
        read_failed: false,
    };
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Err(_) => {
                drained.read_failed = true;
                break;
            }
            Ok(read) => {
                let retained = read.min(limit.saturating_sub(drained.bytes.len()));
                drained.bytes.extend_from_slice(&chunk[..retained]);
                drained.overflowed |= retained < read;
            }
        }
    }
    drained
}

pub(super) fn append_post_reason(slot: &mut Option<String>, reason: &str) {
    match slot {
        Some(existing) if existing.split('+').any(|item| item == reason) => {}
        Some(existing) => {
            existing.push('+');
            existing.push_str(reason);
        }
        None => *slot = Some(reason.to_string()),
    }
}

/// Capture a bounded auxiliary command without risking pipe-buffer deadlock.
/// Reader threads drain concurrently; on timeout the local process is killed.
pub(super) fn bounded_command_output(
    command: std::process::Command,
    timeout: Duration,
) -> BoundedCommandOutput {
    bounded_command_output_with_limit(command, timeout, REMOTE_RECEIPT_OUTPUT_LIMIT)
}

pub(super) fn bounded_command_output_with_limit(
    mut command: std::process::Command,
    timeout: Duration,
    output_limit: usize,
) -> BoundedCommandOutput {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let Ok(mut child) = command.spawn() else {
        return BoundedCommandOutput::SpawnFailed;
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        stdout
            .map(|pipe| drain_capped(pipe, output_limit))
            .unwrap_or_default()
    });
    let stderr_reader = std::thread::spawn(move || {
        stderr
            .map(|pipe| drain_capped(pipe, output_limit))
            .unwrap_or_default()
    });

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = stdout_reader.join().unwrap_or_default();
                let _ = stderr_reader.join();
                return BoundedCommandOutput::Completed {
                    success: status.success(),
                    stdout: stdout.bytes,
                    stdout_overflowed: stdout.overflowed,
                    stdout_read_failed: stdout.read_failed,
                };
            }
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let cleanup_confirmed = child.kill().is_ok()
                    && wait_for_bounded_child_exit(&mut child, Duration::from_secs(1));
                if cleanup_confirmed {
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                }
                return BoundedCommandOutput::TimedOut { cleanup_confirmed };
            }
            Err(_) => {
                let cleanup_confirmed = child.kill().is_ok()
                    && wait_for_bounded_child_exit(&mut child, Duration::from_secs(1));
                if cleanup_confirmed {
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                }
                return BoundedCommandOutput::Failed { cleanup_confirmed };
            }
        }
    }
}

pub(super) struct FetchedReceipt {
    pub(super) snapshot: Option<ReceiptSnapshot>,
    pub(super) failure_reason: Option<&'static str>,
}

pub(super) fn fetch_and_snapshot_receipt(
    command: std::process::Command,
    timeout: Duration,
    snapshot_limit: u64,
    prepared: &PreparedReceipt,
    snapshot_path: PathBuf,
) -> FetchedReceipt {
    let limit = usize::try_from(snapshot_limit).unwrap_or(usize::MAX);
    match bounded_command_output_with_limit(command, timeout, limit) {
        BoundedCommandOutput::Completed {
            success: true,
            stdout,
            stdout_overflowed: false,
            stdout_read_failed: false,
        } if !stdout.is_empty() => {
            if prepared.write_fetched(&stdout).is_ok() {
                let sha256 = format!("{:x}", sha2::Sha256::digest(&stdout));
                FetchedReceipt {
                    snapshot: Some(ReceiptSnapshot {
                        path: snapshot_path,
                        bytes: stdout,
                        sha256,
                    }),
                    failure_reason: None,
                }
            } else {
                FetchedReceipt {
                    snapshot: None,
                    failure_reason: Some("remote-receipt-fetch-failed"),
                }
            }
        }
        BoundedCommandOutput::Completed {
            stdout_overflowed: true,
            ..
        } => FetchedReceipt {
            snapshot: None,
            failure_reason: Some("remote-receipt-fetch-too-large"),
        },
        BoundedCommandOutput::Completed {
            stdout_read_failed: true,
            ..
        } => FetchedReceipt {
            snapshot: None,
            failure_reason: Some("remote-receipt-fetch-read-failed"),
        },
        BoundedCommandOutput::TimedOut {
            cleanup_confirmed: true,
        } => FetchedReceipt {
            snapshot: None,
            failure_reason: Some("remote-receipt-fetch-timeout"),
        },
        BoundedCommandOutput::TimedOut {
            cleanup_confirmed: false,
        } => FetchedReceipt {
            snapshot: None,
            failure_reason: Some("remote-receipt-fetch-timeout-unconfirmed"),
        },
        BoundedCommandOutput::Failed {
            cleanup_confirmed: false,
        } => FetchedReceipt {
            snapshot: None,
            failure_reason: Some("remote-receipt-fetch-failed-unconfirmed"),
        },
        _ => FetchedReceipt {
            snapshot: None,
            failure_reason: Some("remote-receipt-fetch-failed"),
        },
    }
}

pub(super) fn wait_for_bounded_child_exit(
    child: &mut std::process::Child,
    timeout: Duration,
) -> bool {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => return false,
        }
    }
}
