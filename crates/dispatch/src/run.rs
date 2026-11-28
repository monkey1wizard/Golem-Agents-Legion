//! In-process dispatch flow shared by the `gal-dispatch` bin and `gal pipeline`.
//!
//! Extracted from the bin's `main` so the single `gal` binary can run a headless
//! dispatch without spawning a separate `gal-dispatch` executable (which is not in
//! the end-user release artifact). The safety gate (routing present +
//! executor available + authenticated) lives here, so both entry points share it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::cli::DispatchArgs;
use crate::cli::HostAttemptOpenOptions;
use crate::dispatch::{
    executor_readiness, prepare_receipt_path, receipt_snapshot_limit,
    render_dispatch_marker_suffix, render_routed_dispatch_marker_suffix,
    spawn_executor_with_context, AttemptContext, AttemptEvidence, CleanupDisposition,
    DispatchError, DispatchQuota, PreparedReceipt, Readiness, ReceiptSnapshot, SpawnConfig,
    TerminalState, LEASE_ROOT, RECEIPT_LEASE_CLEANUP_MARKER,
};

const REMOTE_RECEIPT_FRESHNESS_EXIT: i32 = 73;
const REMOTE_RECEIPT_FRESHNESS_MARKER: &str = "GAL_REMOTE_RECEIPT_FRESHNESS_FAILED";
static REMOTE_RECEIPT_LEASE_SEQ: AtomicU64 = AtomicU64::new(0);
const REMOTE_RECEIPT_POST_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_RECEIPT_OUTPUT_LIMIT: usize = 1024 * 1024;
use crate::executors::{self, SpecDelivery};
use crate::routing::{
    load_routing, load_routing_default, load_selected_route, load_selected_route_default,
    RouteEntry, RoutingTable, SelectedRoute,
};
use crate::stage::{DispatchMode, Phase};
use sha2::Digest;

pub(crate) fn red_proof_scope(prompt: &Path) -> Option<&str> {
    prompt.file_name()?.to_str()?.strip_suffix(".prompt.md")
}

pub fn remove_red_proof_worktrees(
    workdir: &Path,
    plan_scope: &str,
    task: &str,
) -> Result<Vec<PathBuf>, String> {
    for component in [plan_scope, task] {
        let mut parts = Path::new(component).components();
        if !matches!(parts.next(), Some(std::path::Component::Normal(_))) || parts.next().is_some()
        {
            return Err(format!("{component}: invalid path component"));
        }
    }
    let root = workdir
        .join(".dev/pipeline")
        .join(plan_scope)
        .join(task)
        .join("red-proof");
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", root.display())),
    };
    let workdir_root = workdir
        .canonicalize()
        .map_err(|error| format!("{}: {error}", workdir.display()))?;
    if !root.starts_with(&workdir_root) {
        return Err(format!(
            "{}: red-proof directory escapes workdir",
            root.display()
        ));
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .map_err(|error| format!("{}: {error}", workdir.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{}: {}",
            workdir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut removed = Vec::new();
    for field in output.stdout.split(|byte| *byte == 0) {
        let Some(path) = field.strip_prefix(b"worktree ") else {
            continue;
        };
        let path =
            std::str::from_utf8(path).map_err(|error| format!("{}: {error}", workdir.display()))?;
        let path = PathBuf::from(path);
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if canonical != root && canonical.starts_with(&root) {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(workdir)
                .args(["worktree", "remove", "--force"])
                .arg(&path)
                .output()
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if !output.status.success() {
                let cause = String::from_utf8_lossy(&output.stderr);
                if !cause.contains("Filename too long") {
                    return Err(format!("{}: {}", path.display(), cause.trim()));
                }
                let retry = std::process::Command::new("git")
                    .arg("-C")
                    .arg(workdir)
                    .args(["-c", "core.longpaths=true", "worktree", "remove", "--force"])
                    .arg(&path)
                    .output()
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                if !retry.status.success() {
                    let cause = String::from_utf8_lossy(&retry.stderr);
                    if !cause.contains("Filename too long")
                        && !cause.contains("is not a working tree")
                    {
                        return Err(format!("{}: {}", path.display(), cause.trim()));
                    }
                    let removal = std::fs::remove_dir_all(&canonical);
                    let prune = std::process::Command::new("git")
                        .arg("-C")
                        .arg(workdir)
                        .args(["worktree", "prune"])
                        .output();
                    if let Err(error) = removal {
                        return Err(format!("{}: {error}", path.display()));
                    }
                    let prune = prune.map_err(|error| format!("{}: {error}", path.display()))?;
                    if !prune.status.success() {
                        return Err(format!(
                            "{}: {}",
                            path.display(),
                            String::from_utf8_lossy(&prune.stderr).trim()
                        ));
                    }
                }
            }
            removed.push(path);
        }
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["worktree", "prune"])
        .output()
        .map_err(|error| format!("{}: {error}", workdir.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{}: {}",
            workdir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(removed)
}

/// Print one dispatch banner/marker line to stdout, or to stderr when `quiet`
/// is set (so a caller capturing clean machine-readable stdout, e.g. a
/// `--json` smoke report, is never corrupted by dispatch's own banner text).
fn emit_line(quiet: bool, line: &str) {
    if quiet {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

fn host_attempt_marker(owner: &str, tier: &str, model: &str, effort: Option<&str>) -> String {
    format!(
        "HOST_SUBAGENT_ATTEMPT: {owner} tier={tier} model={model} effort={}",
        effort.unwrap_or("none")
    )
}

fn host_attempt_advisory(owner: &str) -> String {
    format!(
        "HOST_SUBAGENT_ADVISORY: {owner} prior accepted attempt failed at standard tier, tier unchanged. Rerun with --tier deep --tier-reason <reason> to raise it"
    )
}

/// The stderr warning OPEN prints when the configured entry for the selected host and tier
/// is invalid and the built-in default is used in its place.
fn host_model_fallback_warning(
    host: &str,
    tier: &str,
    detail: &str,
    fallback: &crate::model_tier::ModelEffort,
) -> String {
    format!(
        "HOST_SUBAGENT_WARNING: hostSubagentModels.{host}.{tier} ignored: {detail}; using built-in default model={} effort={}",
        fallback.model,
        fallback.effort.as_deref().unwrap_or("none")
    )
}

/// The banner lines an accepted host OPEN prints, in emission order: the attempt marker,
/// then the prior-standard advisory only when the prior accepted attempt failed at standard
/// and the selected tier is still standard. A reasoned deep or light override prints no advisory.
fn host_open_lines(
    owner: &str,
    tier: &str,
    model: &str,
    effort: Option<&str>,
    prior_standard_failure: bool,
) -> Vec<String> {
    let mut lines = vec![host_attempt_marker(owner, tier, model, effort)];
    if prior_standard_failure && tier == "standard" {
        lines.push(host_attempt_advisory(owner));
    }
    lines
}

#[cfg(test)]
mod host_attempt_marker_tests {
    #[test]
    fn host_subagent_tier_attempt_marker_carries_resolved_values() {
        assert_eq!(
            super::host_attempt_marker("attempt-1", "standard", "sonnet", None),
            "HOST_SUBAGENT_ATTEMPT: attempt-1 tier=standard model=sonnet effort=none"
        );
    }

    #[test]
    fn host_subagent_prior_standard_advisory_line_is_stable() {
        assert_eq!(
            super::host_attempt_advisory("attempt-1"),
            "HOST_SUBAGENT_ADVISORY: attempt-1 prior accepted attempt failed at standard tier, tier unchanged. Rerun with --tier deep --tier-reason <reason> to raise it"
        );
        assert!(super::host_attempt_advisory("attempt-1").contains("--tier deep --tier-reason"));
    }

    #[test]
    fn host_subagent_prior_standard_advisory_emits_once_at_standard() {
        let lines = super::host_open_lines("attempt-1", "standard", "sonnet", None, true);
        let advisories = lines
            .iter()
            .filter(|line| line.starts_with("HOST_SUBAGENT_ADVISORY:"))
            .count();
        assert_eq!(advisories, 1);
        assert_eq!(
            lines,
            vec![
                super::host_attempt_marker("attempt-1", "standard", "sonnet", None),
                super::host_attempt_advisory("attempt-1"),
            ]
        );
    }

    #[test]
    fn host_subagent_prior_standard_advisory_suppressed_at_deep_override() {
        let lines = super::host_open_lines("attempt-1", "deep", "opus", None, true);
        assert!(lines
            .iter()
            .all(|line| !line.starts_with("HOST_SUBAGENT_ADVISORY:")));
        assert_eq!(
            lines,
            vec![super::host_attempt_marker(
                "attempt-1",
                "deep",
                "opus",
                None
            )]
        );
    }

    #[test]
    fn host_subagent_prior_standard_advisory_suppressed_at_light() {
        let lines = super::host_open_lines("attempt-1", "light", "haiku", None, true);
        assert!(lines
            .iter()
            .all(|line| !line.starts_with("HOST_SUBAGENT_ADVISORY:")));
        assert_eq!(
            lines,
            vec![super::host_attempt_marker(
                "attempt-1",
                "light",
                "haiku",
                None
            )]
        );
    }

    #[test]
    fn host_subagent_open_emits_no_advisory_without_prior_standard() {
        let lines = super::host_open_lines("attempt-1", "light", "haiku", None, false);
        assert!(lines
            .iter()
            .all(|line| !line.starts_with("HOST_SUBAGENT_ADVISORY:")));
        assert_eq!(
            lines,
            vec![super::host_attempt_marker(
                "attempt-1",
                "light",
                "haiku",
                None
            )]
        );
    }
}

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

enum BoundedCommandOutput {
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
struct CappedDrain {
    bytes: Vec<u8>,
    overflowed: bool,
    read_failed: bool,
}

fn drain_capped<R: std::io::Read>(mut reader: R, limit: usize) -> CappedDrain {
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

fn append_post_reason(slot: &mut Option<String>, reason: &str) {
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
fn bounded_command_output(
    command: std::process::Command,
    timeout: Duration,
) -> BoundedCommandOutput {
    bounded_command_output_with_limit(command, timeout, REMOTE_RECEIPT_OUTPUT_LIMIT)
}

fn bounded_command_output_with_limit(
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

struct FetchedReceipt {
    snapshot: Option<ReceiptSnapshot>,
    failure_reason: Option<&'static str>,
}

fn fetch_and_snapshot_receipt(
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

fn wait_for_bounded_child_exit(child: &mut std::process::Child, timeout: Duration) -> bool {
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

/// Run one headless dispatch: load routing → safety gate → adapter → spawn →
/// emit the `--- GAL DISPATCH ---` marker. The spec is the full task spec text.
pub fn run_dispatch(args: &DispatchArgs, spec: &str) -> DispatchOutcome {
    run_dispatch_with_context(args, spec, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingInvalid(pub String);

/// Resolve requested execution mode while preserving invalid-route safety.
pub fn resolve_dispatch_mode(
    phase: Phase,
    selected_route: &SelectedRoute,
    pinned_mode: Option<DispatchMode>,
    pinned_host: Option<&str>,
) -> Result<DispatchMode, RoutingInvalid> {
    match selected_route {
        SelectedRoute::Invalid(detail) => Err(RoutingInvalid(detail.clone())),
        SelectedRoute::Route(_) if phase == Phase::FinalizeReview => Ok(DispatchMode::Routed),
        SelectedRoute::Route(_) if pinned_mode == Some(DispatchMode::HostSubagent) => {
            Ok(DispatchMode::HostSubagent)
        }
        SelectedRoute::Route(_) => Ok(DispatchMode::Routed),
        SelectedRoute::Absent if pinned_mode == Some(DispatchMode::HostSubagent) => {
            Ok(DispatchMode::HostSubagent)
        }
        SelectedRoute::Absent if pinned_host.is_some() => Ok(DispatchMode::HostSubagent),
        SelectedRoute::Absent => Ok(DispatchMode::Text),
    }
}

#[cfg(test)]
mod dispatch_mode_tests {
    use super::*;

    fn route() -> SelectedRoute {
        SelectedRoute::Route(RouteEntry {
            executor: "test".into(),
            model: "test-model".into(),
            ssh_target: None,
            remote_workdir: None,
            effort: None,
            timeout_secs: None,
        })
    }

    #[test]
    fn resolve_dispatch_mode_absent_route_selects_text_without_host() {
        assert_eq!(
            resolve_dispatch_mode(Phase::Implement, &SelectedRoute::Absent, None, None),
            Ok(DispatchMode::Text)
        );
    }

    #[test]
    fn resolve_dispatch_mode_absent_route_selects_host_for_pinned_host() {
        assert_eq!(
            resolve_dispatch_mode(
                Phase::Implement,
                &SelectedRoute::Absent,
                None,
                Some("claude")
            ),
            Ok(DispatchMode::HostSubagent)
        );
    }

    #[test]
    fn resolve_dispatch_mode_host_request_overrides_present_route() {
        assert_eq!(
            resolve_dispatch_mode(
                Phase::Implement,
                &route(),
                Some(DispatchMode::HostSubagent),
                None
            ),
            Ok(DispatchMode::HostSubagent)
        );
    }

    #[test]
    fn resolve_dispatch_mode_present_route_defaults_to_routed() {
        assert_eq!(
            resolve_dispatch_mode(Phase::Implement, &route(), None, Some("codex")),
            Ok(DispatchMode::Routed)
        );
    }

    #[test]
    fn resolve_dispatch_mode_finalize_review_keeps_present_auditor_route() {
        assert_eq!(
            resolve_dispatch_mode(
                Phase::FinalizeReview,
                &route(),
                Some(DispatchMode::HostSubagent),
                None
            ),
            Ok(DispatchMode::Routed)
        );
    }

    #[test]
    fn resolve_dispatch_mode_invalid_route_wins_over_host_request() {
        assert!(resolve_dispatch_mode(
            Phase::Implement,
            &SelectedRoute::Invalid("bad".into()),
            Some(DispatchMode::HostSubagent),
            Some("codex")
        )
        .is_err());
    }
}

pub fn run_dispatch_with_context(
    args: &DispatchArgs,
    spec: &str,
    context: Option<&AttemptContext>,
) -> DispatchOutcome {
    let availability_evidence =
        std::cell::RefCell::new(crate::availability::Availability::Unknown { evidence: vec![] });
    let degraded_evidence = || AttemptEvidence {
        provider_started: Some(false),
        availability: availability_evidence.borrow().clone(),
        receipt_snapshot: None,
        cleanup: CleanupDisposition::Unknown,
        evidence_contract: crate::dispatch::EvidenceContract::V1,
        attempt_id: None,
        prompt_sha256: None,
        spec_sha256: None,
        commit: None,
        process: None,
        ownership: crate::dispatch::OwnershipVerdict::Unknown,
        provider_session: None,
        worktree_observation: None,
    };
    let degraded = |exit_code: u8, reason: &str| DispatchOutcome {
        exit_code,
        terminal_state: None,
        session_id: None,
        log_path: None,
        reason: Some(reason.to_string()),
        evidence: degraded_evidence(),
        quota: DispatchQuota::NotAttempted,
        usage: crate::dispatch::DispatchUsage::not_attempted(),
    };

    // Pre-route-resolution suffix: provenance only, no `effort` field (no route is
    // known yet). Used only by the `no-routing` marker below, which by definition
    // never resolves an entry. Shadowed with the routed variant immediately after
    // route resolution — see the comment there — so every later marker in this run
    // carries the same routed effort and can never drift from
    // `SpawnConfig.contract_provenance`, which is propagated from this same `args` value.
    let marker_suffix = render_dispatch_marker_suffix(&args.contract_provenance);
    let role = args.phase.role();
    // A research dispatch (`args.worker` set) renders the marker's `role=` field
    // as `RESEARCHER#<n>` so a worker fan-out is distinguishable in dispatch logs.
    // Routing lookups (`routing.get(role)`) always use the bare `role` above —
    // routing table keys are never per-worker. Pipeline dispatch (`worker: None`)
    // keeps the bare role name unchanged.
    let role_display: std::borrow::Cow<'static, str> = match args.worker {
        Some(n) => std::borrow::Cow::Owned(format!("{role}#{n}")),
        None => std::borrow::Cow::Borrowed(role),
    };

    let routed_binding = context.and_then(|context| context.one_shot_route.as_ref());
    let selected_route = if let Some(binding) = routed_binding {
        SelectedRoute::Route(binding.route().clone())
    } else {
        match &args.routing_path {
            Some(path) => load_selected_route(path, role),
            None => load_selected_route_default(role),
        }
    };
    let mode = if routed_binding.is_some() {
        DispatchMode::Routed
    } else {
        match resolve_dispatch_mode(
            args.phase,
            &selected_route,
            args.pinned_mode,
            args.pinned_host.as_deref(),
        ) {
            Ok(mode) => mode,
            // Preserve the legacy permissive route loader for ordinary dispatches.
            // Strict invalid-route handling is needed when resolving a pinned request
            // and for finalize-review, whose route safety gate predates mode selection.
            Err(_)
                if args.pinned_mode.is_none()
                    && args.pinned_host.is_none()
                    && args.phase != Phase::FinalizeReview =>
            {
                DispatchMode::Routed
            }
            Err(_) => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor=none reason=routing-invalid{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                    ),
                );
                eprintln!(
                    "gal dispatch: routing for role {role_display} is present but unusable; refusing to degrade"
                );
                return degraded(2, "routing-invalid");
            }
        }
    };

    if mode == DispatchMode::HostSubagent {
        return open_host_attempt(args, spec, args.host_attempt.as_ref());
    }

    // `finalize-review` delivers only through its receipt, so it requires one with or
    // without contract provenance.
    let receipt_required = args.phase == crate::stage::Phase::FinalizeReview
        || (args.contract_provenance.is_some()
            && matches!(args.phase.as_str(), "test" | "audit" | "implement"));
    if receipt_required && args.receipt_path.is_none() {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor=none reason=pipeline-receipt-required{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
            ),
        );
        eprintln!(
            "gal dispatch: pipeline dispatch requires a receipt path; cannot dispatch without --receipt"
        );
        return degraded(2, "pipeline-receipt-required");
    }

    let mut routing = if args.phase == crate::stage::Phase::FinalizeReview
        && routed_binding.is_none()
    {
        // Strict selected-route loading: only a genuinely absent route may reach the
        // `no-routing` degrade below. A present but unusable route stops the review.
        let selected = match &args.routing_path {
            Some(p) => load_selected_route(p, role),
            None => load_selected_route_default(role),
        };
        match selected {
            SelectedRoute::Absent => RoutingTable::default(),
            SelectedRoute::Route(entry) => {
                let mut table = RoutingTable::default();
                table.entries.insert(role.to_string(), entry);
                table
            }
            SelectedRoute::Invalid(detail) => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor=none reason=routing-invalid{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                    ),
                );
                eprintln!(
                    "gal dispatch: routing for role {role_display} is present but unusable: {detail}; refusing to degrade"
                );
                return degraded(2, "routing-invalid");
            }
        }
    } else if mode == DispatchMode::Text {
        RoutingTable::default()
    } else {
        match &args.routing_path {
            Some(p) => load_routing(p),
            None => load_routing_default(),
        }
    };
    if let Some(binding) = routed_binding {
        routing
            .entries
            .insert(role.to_string(), binding.route().clone());
    }
    for w in &routing.warnings {
        eprintln!("warning: {w}");
    }

    let no_routing_host_suffix = if mode == DispatchMode::Text {
        " host=none"
    } else {
        ""
    };

    let selected_entry = routed_binding
        .map(|binding| binding.route())
        .or_else(|| routing.get(role));
    let entry = match selected_entry {
        None => {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor=none reason=no-routing{no_routing_host_suffix}{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                ),
            );
            eprintln!(
                "gal dispatch: no executor configured for role {role_display}; falling back to text dispatch"
            );
            return degraded(2, "no-routing");
        }
        Some(e) => e,
    };

    let marker_suffix =
        render_routed_dispatch_marker_suffix(entry.effort.as_deref(), &args.contract_provenance);

    let executor_name = &entry.executor;
    let model = &entry.model;

    if entry.ssh_target.is_some() != entry.remote_workdir.is_some() {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor={} model={} reason=remote-missing-workdir{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
                executor_name,
                model,
            ),
        );
        eprintln!(
            "gal dispatch: role '{role_display}' has sshTarget/remoteWorkdir half-configured; both are required for remote dispatch"
        );
        return degraded(2, "remote-missing-workdir");
    }

    // Remote commands are composed for a POSIX SSH login shell. A drive-letter
    // workdir identifies a Windows remote shell, which cannot execute that command.
    if executor_name == "agy"
        && entry.is_remote()
        && entry
            .remote_workdir
            .as_deref()
            .is_some_and(|workdir| workdir.as_bytes().get(1) == Some(&b':'))
    {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor={} model={} reason=session-evidence-unsupported-shell{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
                executor_name,
                model,
            ),
        );
        return degraded(2, "session-evidence-unsupported-shell");
    }

    // When the route sets `effort`, it must be honorable before we spawn:
    //   (a) the resolved adapter must opt in via `supports_effort()` (fail-closed
    //       default is `false`, so agy / unknown executors reject here), else
    //       `unsupported-effort`;
    //   (b) the value must be a non-empty argv-safe token `[A-Za-z0-9._-]+` (it is
    //       embedded in the Codex TOML override and every native flag), else
    //       `invalid-effort`.
    // Never silently ignore, never warn-and-continue.
    if let Some(effort) = entry.effort.as_deref() {
        let supported = executors::get_adapter(executor_name)
            .map(|a| a.supports_effort())
            .unwrap_or(false);
        if !supported {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor={} model={} reason=unsupported-effort{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                    executor_name,
                    model,
                ),
            );
            eprintln!(
                "gal dispatch: role '{role_display}' sets effort but executor '{executor_name}' cannot honor it; remove `effort` from this route or route it to an executor that supports it"
            );
            return degraded(2, "unsupported-effort");
        }
        if !is_valid_effort(effort) {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor={} model={} reason=invalid-effort{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                    executor_name,
                    model,
                ),
            );
            eprintln!(
                "gal dispatch: role '{role_display}' effort value is not a valid argv-safe token (allowed: [A-Za-z0-9._-]); refusing to embed it in a native flag"
            );
            return degraded(2, "invalid-effort");
        }
    }

    let snapshot_limit = match receipt_snapshot_limit() {
        Ok(limit) => limit,
        Err(error) => {
            eprintln!("gal dispatch: {error}");
            return degraded(2, "receipt-preparation-failed");
        }
    };

    let launch_executable = if entry.is_remote() {
        "ssh"
    } else {
        executor_name
    };
    let resolved_availability = resolve_launch_availability(launch_executable);
    *availability_evidence.borrow_mut() = resolved_availability.clone();
    if !resolved_availability.permits_attempt() {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor={} model={} reason=executor-unavailable{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
                executor_name,
                model,
            ),
        );
        eprintln!(
            "gal dispatch: executor launch path is missing, denied, or unknown; falling back to text dispatch"
        );
        return degraded(2, "executor-unavailable");
    }

    let mut remote_local_receipt: Option<PreparedReceipt> = None;
    let mut remote_receipt_lease: Option<RemoteReceiptLease> = None;
    let mut cfg = if entry.is_remote() {
        let delivery_is_cliflag = executors::get_adapter(executor_name)
            .map(|a| {
                let input = executors::AdapterInvocationInput {
                    model,
                    workdir: &args.workdir,
                    spec,
                    effort: None,
                    mcp_disable_servers: &[],
                    timeout_secs: None,
                };
                matches!(
                    a.build_invocation(&input).delivery,
                    SpecDelivery::CliFlag(_)
                )
            })
            .unwrap_or(false);
        if delivery_is_cliflag {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor={} model={} reason=remote-cliflag-unsupported{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                    executor_name,
                    model,
                ),
            );
            eprintln!(
                "gal dispatch: executor '{executor_name}' delivers its spec via a CLI flag, which cannot be safely forwarded over ssh; remote dispatch is unsupported for this executor in v1"
            );
            return degraded(2, "remote-cliflag-unsupported");
        }

        // ── receipt mapping: reject an explicit absolute --receipt on a remote
        // route before composing — the control-node absolute path must never reach
        // the remote spec (`remote-absolute-receipt-unsupported`) ──
        if let Some(local_receipt) = &args.receipt_path {
            if derive_receipt_rel_path(local_receipt, &args.workdir).is_none() {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor={} model={} reason=remote-absolute-receipt-unsupported{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                        executor_name,
                        model,
                    ),
                );
                eprintln!(
                    "gal dispatch: an explicit absolute --receipt cannot be mapped to a workdir-relative remote path; pass a receipt under the workdir instead"
                );
                return degraded(2, "remote-absolute-receipt-unsupported");
            }
            remote_local_receipt = match prepare_receipt_path(&args.workdir, local_receipt) {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                    emit_line(
                        args.stdout_quiet,
                        &format!(
                            "Dispatch: phase={} task={} role={} executor={} model={} reason=receipt-preparation-failed{marker_suffix}",
                            args.phase.as_str(),
                            args.task,
                            role_display,
                            executor_name,
                            model,
                        ),
                    );
                    eprintln!("gal dispatch: {error}");
                    return degraded(2, "receipt-preparation-failed");
                }
            };
            remote_receipt_lease =
                derive_receipt_rel_path(local_receipt, &args.workdir).map(RemoteReceiptLease::new);
        }

        // ── pre-run guard: remote checkout must be at the control node's current
        // HEAD and clean before this run starts, so a multi-task remote pipeline never
        // silently stacks task N's leftover diff onto task N+1's fetch ──
        if let (Some(target), Some(remote_workdir)) = (&entry.ssh_target, &entry.remote_workdir) {
            let expected_head = local_git_head(&args.workdir);
            let guard_ok = match expected_head {
                Some(head) => {
                    let guard_cmd = guard_command(remote_workdir, &head);
                    let guard_argv = ssh_args(target, &guard_cmd);
                    match std::process::Command::new("ssh").args(&guard_argv).output() {
                        Ok(out) => {
                            out.status.success()
                                && String::from_utf8_lossy(&out.stdout).contains("PARITY_OK")
                        }
                        Err(_) => false,
                    }
                }
                None => false,
            };
            if !guard_ok {
                let cleanup_error = remote_local_receipt
                    .as_mut()
                    .and_then(|prepared| prepared.release_checked().err());
                let reason = if cleanup_error.is_some() {
                    "remote-guard-failed+receipt-lease-cleanup-failed"
                } else {
                    "remote-guard-failed"
                };
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor={} model={} reason={reason}{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                        executor_name,
                        model,
                    ),
                );
                if let Some(error) = cleanup_error {
                    eprintln!("gal dispatch: {error}");
                } else {
                    eprintln!(
                        "gal dispatch: remote checkout at '{remote_workdir}' is not at the control node's HEAD, is not clean, or the guard could not be evaluated; re-sync the remote checkout before retrying"
                    );
                }
                return degraded(2, reason);
            }
        }

        build_remote_spawn_config_with_lease(entry, args, spec, remote_receipt_lease.as_ref())
    } else {
        match executor_readiness(executor_name) {
            Readiness::Ready => {}
            Readiness::Unauthenticated { hint } => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor={} model={} reason=executor-unauthenticated-confirmed{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                        executor_name,
                        model,
                    ),
                );
                eprintln!(
                    "gal dispatch: executor '{executor_name}' is not authenticated for confirmed headless use; {hint}"
                );
                return degraded(2, "executor-unauthenticated-confirmed");
            }
            Readiness::Unknown { message } => {
                eprintln!("warning: gal dispatch: {message}");
            }
        }

        // Copilot slims its host-loaded MCP servers so a headless prompt-mode run does
        // not overflow before writing the receipt. The disable list is derived from
        // Copilot's own `~/.copilot/mcp-config.json`; other executors get an empty list.
        let mcp_disable: Vec<String> = if executor_name == "copilot" {
            let (names, warn) = copilot_mcp_disable_names(copilot_mcp_config_path());
            if let Some(w) = warn {
                eprintln!("warning: gal dispatch: {w}");
            }
            names
        } else {
            Vec::new()
        };

        build_local_spawn_config(entry, args, spec, &mcp_disable)
    };

    let is_remote_dispatch = entry.is_remote();
    let bound_test_scope = context
        .filter(|context| {
            matches!(
                context.invocation,
                crate::dispatch::InvocationKind::Pipeline
            )
        })
        .filter(|_| args.phase == Phase::Test)
        .and_then(|context| context.canonical_prompt.as_deref())
        .and_then(red_proof_scope);
    if is_remote_dispatch && bound_test_scope.is_some() {
        let workdir = entry.remote_workdir.as_deref().unwrap_or_default();
        let target_prefix = context
            .and_then(|context| context.canonical_prompt.as_deref())
            .and_then(|prompt| remote_target_dir_prefix(workdir, prompt));
        if let (Some(prefix), Some(command)) = (target_prefix, cfg.executor_args.last_mut()) {
            *command = format!("{prefix}{command}");
        }
    }

    let (mut result, mut attempt_evidence) = match spawn_executor_with_context(&cfg, context) {
        Ok(r) => r,
        Err(e) => {
            let cleanup_error = remote_local_receipt
                .as_mut()
                .and_then(|prepared| prepared.release_checked().err());
            let primary_reason = if matches!(
                e,
                DispatchError::ReceiptPrepare(_) | DispatchError::ReceiptPrepareCleanup(_)
            ) {
                "receipt-preparation-failed"
            } else {
                "log-error"
            };
            let cleanup_failed = cleanup_error.is_some()
                || matches!(
                    e,
                    DispatchError::ReceiptCleanup(_) | DispatchError::ReceiptPrepareCleanup(_)
                );
            let reason = if cleanup_failed {
                format!("{primary_reason}+receipt-lease-cleanup-failed")
            } else {
                primary_reason.to_string()
            };
            eprintln!("gal dispatch: {e}");
            if let Some(error) = cleanup_error {
                eprintln!("gal dispatch: {error}");
            }
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} executor={} model={} reason={reason}{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    executor_name,
                    model,
                ),
            );
            return degraded(2, &reason);
        }
    };

    if is_remote_dispatch {
        // The observed child is only the local SSH transport. It does not prove
        // whether the provider process started on the remote host.
        attempt_evidence.provider_started = None;
    }

    let mut post_reason: Option<String> = None;
    if let Some(line) = result
        .stderr
        .lines()
        .find(|line| line.starts_with("red-proof cleanup failed:"))
    {
        post_reason = Some(line.to_owned());
    }
    if result.stderr.contains(RECEIPT_LEASE_CLEANUP_MARKER) {
        append_post_reason(&mut post_reason, "receipt-lease-cleanup-failed");
    }
    let remote_freshness_failed = is_remote_dispatch
        && result.exit_code == Some(REMOTE_RECEIPT_FRESHNESS_EXIT)
        && result.stderr.contains(REMOTE_RECEIPT_FRESHNESS_MARKER);
    if remote_freshness_failed {
        append_post_reason(&mut post_reason, "remote-receipt-freshness-failed");
    }
    let mut remote_red_proof_failed = false;
    if is_remote_dispatch {
        if let (Some(scope), Some(target), Some(remote_workdir)) =
            (bound_test_scope, &entry.ssh_target, &entry.remote_workdir)
        {
            let failure = if result.exit_code.is_none() || result.exit_code == Some(255) {
                Some(format!("{remote_workdir}: writer state unknown"))
            } else {
                let script = r#"import os, subprocess, sys
w, scope, task = sys.argv[1:]
try:
    for part in (scope, task):
        if not part or part in ('.', '..') or '/' in part or '\\' in part:
            raise ValueError(part + ': invalid path component')
    base = os.path.realpath(w)
    root = os.path.realpath(os.path.join(base, '.dev', 'pipeline', scope, task, 'red-proof'))
    if os.path.commonpath((base, root)) != base:
        raise ValueError(root + ': red-proof directory escapes workdir')
    if not os.path.exists(root):
        sys.exit(0)
    def git(*args):
        return subprocess.run(['git', '-C', w, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    listing = git('worktree', 'list', '--porcelain', '-z')
    if listing.returncode:
        raise RuntimeError(w + ': ' + os.fsdecode(listing.stderr).strip())
    for field in listing.stdout.split(b'\0'):
        if not field.startswith(b'worktree '):
            continue
        path = os.fsdecode(field[9:])
        canonical = os.path.realpath(path)
        if os.path.exists(path) and canonical != root and os.path.commonpath((root, canonical)) == root:
            removed = git('worktree', 'remove', '--force', path)
            if removed.returncode:
                raise RuntimeError(path + ': ' + os.fsdecode(removed.stderr).strip())
    prune = git('worktree', 'prune')
    if prune.returncode:
        raise RuntimeError(w + ': ' + os.fsdecode(prune.stderr).strip())
except Exception as error:
    print(str(error), flush=True)
    sys.exit(1)
"#;
                let command = format!(
                    "python3 -c {} {} {} {} 2>&1",
                    shell_quote(script),
                    shell_quote(remote_workdir),
                    shell_quote(scope),
                    shell_quote(&args.task)
                );
                let mut process = std::process::Command::new("ssh");
                process.args(ssh_args(target, &command));
                match bounded_command_output(process, REMOTE_RECEIPT_POST_TIMEOUT) {
                    BoundedCommandOutput::Completed {
                        success: true,
                        stdout_overflowed: false,
                        stdout_read_failed: false,
                        ..
                    } => None,
                    BoundedCommandOutput::Completed { stdout, .. } => Some(format!(
                        "{remote_workdir}: {}",
                        String::from_utf8_lossy(&stdout).trim()
                    )),
                    _ => Some(format!(
                        "{remote_workdir}: remote cleanup could not be confirmed"
                    )),
                }
            };
            if let Some(error) = failure {
                let reason = format!("red-proof cleanup failed: {error}");
                eprintln!("{reason}");
                post_reason = Some(reason);
                result.terminal_state = TerminalState::DisconnectedPartial;
                attempt_evidence.cleanup = CleanupDisposition::Retained;
                if let Some(prepared) = remote_local_receipt.as_mut() {
                    prepared.retain_lease();
                }
                remote_red_proof_failed = true;
            }
        }
    }
    // For a remote dispatch, the receipt (if requested) was written on the *remote*
    // filesystem, never checked by `spawn_executor` (its `SpawnConfig.receipt_path` is always
    // `None` on the remote branch — see `build_remote_spawn_config`). Fetch the remote bytes
    // over ssh into the local receipt path here, then apply the same non-empty-file rule
    // `verify_receipt` uses. Only meaningful when the remote run itself completed cleanly.
    if is_remote_dispatch && result.terminal_state == TerminalState::Completed {
        if let (Some(prepared), Some(configured_receipt), Some(target), Some(remote_workdir)) = (
            &remote_local_receipt,
            &args.receipt_path,
            &entry.ssh_target,
            &entry.remote_workdir,
        ) {
            // Already validated as workdir-relative above; re-derive here rather than
            // threading extra state through `cfg`.
            let receipt_rel =
                derive_receipt_rel_path(configured_receipt, &args.workdir).unwrap_or_default();
            let fetch_cmd = receipt_fetch_command(remote_workdir, &receipt_rel);
            let fetch_argv = ssh_args(target, &fetch_cmd);
            let mut fetch_process = std::process::Command::new("ssh");
            fetch_process.args(&fetch_argv);
            let fetched = fetch_and_snapshot_receipt(
                fetch_process,
                REMOTE_RECEIPT_POST_TIMEOUT,
                snapshot_limit,
                prepared,
                args.workdir.join(configured_receipt),
            );
            attempt_evidence.receipt_snapshot = fetched.snapshot;
            let fetched_ok = attempt_evidence.receipt_snapshot.is_some();
            if let Some(reason) = fetched.failure_reason {
                append_post_reason(&mut post_reason, reason);
            }
            if !fetched_ok {
                result.terminal_state = TerminalState::NoReceipt;
                if !matches!(
                    post_reason.as_deref(),
                    Some(
                        "remote-receipt-fetch-timeout"
                            | "remote-receipt-fetch-timeout-unconfirmed"
                            | "remote-receipt-fetch-failed-unconfirmed"
                            | "remote-receipt-fetch-read-failed"
                            | "remote-receipt-fetch-too-large"
                    )
                ) {
                    append_post_reason(&mut post_reason, "remote-receipt-fetch-failed");
                }
            }
        }
    }

    // The remote lease intentionally outlives the executor SSH process: only
    // release it after the separate receipt-fetch round trip has completed.
    // Owner-token comparison prevents a failed contender from removing the
    // active dispatch's lock. A crash leaves a stale lock and therefore fails
    // later attempts closed until an operator inspects/removes it.
    if is_remote_dispatch
        && !remote_freshness_failed
        && !remote_red_proof_failed
        && result.exit_code.is_some()
    {
        if let (Some(lease), Some(target), Some(remote_workdir)) = (
            &remote_receipt_lease,
            &entry.ssh_target,
            &entry.remote_workdir,
        ) {
            let cleanup_argv = ssh_args(target, &lease.cleanup_command(remote_workdir));
            let mut cleanup_process = std::process::Command::new("ssh");
            cleanup_process.args(&cleanup_argv);
            let cleanup_reason =
                match bounded_command_output(cleanup_process, REMOTE_RECEIPT_POST_TIMEOUT) {
                    BoundedCommandOutput::Completed { success: true, .. } => None,
                    BoundedCommandOutput::TimedOut {
                        cleanup_confirmed: true,
                    } => Some("remote-receipt-lease-cleanup-timeout"),
                    BoundedCommandOutput::TimedOut {
                        cleanup_confirmed: false,
                    } => Some("remote-receipt-lease-cleanup-timeout-unconfirmed"),
                    BoundedCommandOutput::Failed {
                        cleanup_confirmed: false,
                    } => Some("remote-receipt-lease-cleanup-failed-unconfirmed"),
                    _ => Some("remote-receipt-lease-cleanup-failed"),
                };
            if let Some(reason) = cleanup_reason {
                result.terminal_state = TerminalState::DisconnectedPartial;
                append_post_reason(&mut post_reason, reason);
            }
        }
    }

    if let Some(prepared) = remote_local_receipt.as_mut() {
        if let Err(error) = prepared.release_checked() {
            result.terminal_state = TerminalState::DisconnectedPartial;
            let evidence = format!("{RECEIPT_LEASE_CLEANUP_MARKER}: {error}");
            if !result.stderr.is_empty() {
                result.stderr.push('\n');
            }
            result.stderr.push_str(&evidence);
            eprintln!("gal dispatch: {evidence}");
            append_post_reason(&mut post_reason, "receipt-lease-cleanup-failed");
        }
    }

    // File-return: only for the mutating `implement` phase, and only when the remote
    // run itself completed cleanly. Fetch the remote diff as a binary-safe patch, apply it
    // to the control-node workdir, and — only on a successful local apply — clean the remote
    // checkout back to pristine HEAD. Apply failure leaves the remote intact (never cleaned)
    // so the diff can be inspected/retried; the dispatch itself fails loud in that case.
    if is_remote_dispatch
        && args.phase == crate::stage::Phase::Implement
        && result.terminal_state == TerminalState::Completed
    {
        if let (Some(target), Some(remote_workdir)) = (&entry.ssh_target, &entry.remote_workdir) {
            let fetch_argv = ssh_args(target, &diff_fetch_command(remote_workdir));
            match std::process::Command::new("ssh").args(&fetch_argv).output() {
                Ok(out) if out.status.success() => {
                    if !out.stdout.is_empty() {
                        let patch_path = args
                            .workdir
                            .join(".dev")
                            .join("pipeline")
                            .join(format!("{}-remote.patch", args.task));
                        let apply_ok = std::fs::write(&patch_path, &out.stdout).is_ok()
                            && std::process::Command::new("git")
                                .args(["apply", &patch_path.display().to_string()])
                                .current_dir(&args.workdir)
                                .output()
                                .map(|o| o.status.success())
                                .unwrap_or(false);
                        let _ = std::fs::remove_file(&patch_path);
                        if apply_ok {
                            let cleanup_argv = ssh_args(target, &cleanup_command(remote_workdir));
                            let _ = std::process::Command::new("ssh")
                                .args(&cleanup_argv)
                                .output();
                        } else {
                            eprintln!(
                                "gal dispatch: remote diff fetched but `git apply` failed on the control node; remote checkout at '{remote_workdir}' left intact for inspection"
                            );
                            result.terminal_state = TerminalState::DisconnectedPartial;
                        }
                    }
                }
                _ => {
                    eprintln!(
                        "gal dispatch: remote diff-fetch failed; remote checkout at '{remote_workdir}' left intact"
                    );
                    result.terminal_state = TerminalState::DisconnectedPartial;
                }
            }
        }
    }

    // Remote post-processing can downgrade the final dispatch state after `spawn_executor`
    // has already written the ssh-process log. Keep executor-log evidence aligned with
    // the final state that `gal dispatch` returns.
    // Session evidence is resolved below for both local and SSH output. Keep the
    // durable log aligned with the final state and resolved identity.
    let session_id = if let Some(adapter) = executors::get_adapter(executor_name) {
        if executor_name == "agy" {
            match adapter.parse_session_evidence(&result.stdout, None) {
                Ok(Some(session)) => {
                    let session_id = session.session_id;
                    attempt_evidence.provider_session =
                        Some(crate::dispatch::ProviderSessionProvenance {
                            provider: executor_name.clone(),
                            session_id: session_id.clone(),
                        });
                    Some(session_id)
                }
                Ok(None) => {
                    apply_session_evidence_failure(
                        &mut result,
                        &mut post_reason,
                        "session-evidence-missing",
                    );
                    None
                }
                Err(error) => {
                    let reason = session_evidence_failure_token(&error);
                    apply_session_evidence_failure(&mut result, &mut post_reason, reason);
                    None
                }
            }
        } else {
            adapter
                .extract_session_id(&result.stdout)
                .or_else(|| result.session_id.clone())
        }
    } else {
        result.session_id.clone()
    };
    result.session_id = session_id.clone();
    sync_log_postprocessing_with_session(&result.log_path, &result, session_id.as_deref());
    let session_str = session_id.as_deref().unwrap_or("none");
    let reason_suffix = post_reason
        .as_deref()
        .map(|reason| format!(" reason={reason}"))
        .unwrap_or_default();

    emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
    emit_line(
        args.stdout_quiet,
        &format!(
            "Dispatch: phase={} task={} role={} executor={} model={} state={} session_id={} log={}{}{marker_suffix}",
            args.phase.as_str(),
            args.task,
            role_display,
            executor_name,
            model,
            result.terminal_state,
            session_str,
            result.log_path.display(),
            reason_suffix,
        ),
    );

    let exit_code = match result.terminal_state {
        TerminalState::Completed => 0,
        TerminalState::NoReceipt
        | TerminalState::DisconnectedPartial
        | TerminalState::WorkdirEscape
        | TerminalState::NoWriteback
        | TerminalState::WorkdirChanged => 1,
        TerminalState::Timeout
        | TerminalState::TimeoutNoOutput
        | TerminalState::TimeoutMidrun
        | TerminalState::Unavailable => 2,
    };

    DispatchOutcome {
        exit_code,
        terminal_state: Some(result.terminal_state),
        session_id,
        log_path: Some(result.log_path),
        reason: post_reason,
        evidence: attempt_evidence,
        quota: result.quota,
        usage: result.usage,
    }
}

fn open_host_attempt(
    args: &DispatchArgs,
    spec: &str,
    options: Option<&HostAttemptOpenOptions>,
) -> DispatchOutcome {
    let fail = |reason: &str| DispatchOutcome {
        exit_code: 2,
        terminal_state: None,
        session_id: None,
        log_path: None,
        reason: Some(reason.to_owned()),
        evidence: AttemptEvidence {
            provider_started: Some(false),
            availability: crate::availability::Availability::Unknown { evidence: vec![] },
            receipt_snapshot: None,
            cleanup: CleanupDisposition::Retained,
            evidence_contract: crate::dispatch::EvidenceContract::V1,
            attempt_id: None,
            prompt_sha256: None,
            spec_sha256: None,
            commit: None,
            process: None,
            ownership: crate::dispatch::OwnershipVerdict::Unknown,
            provider_session: None,
            worktree_observation: None,
        },
        quota: DispatchQuota::NotAttempted,
        usage: crate::dispatch::DispatchUsage::not_attempted(),
    };
    let Some(options) = options else {
        return fail("host-attempt-context-missing");
    };
    let (Some(mut state), Some(snapshot), Some(task_scope_dir)) = (
        options.state.clone(),
        options.prompt_snapshot.as_ref(),
        options.task_scope_dir.as_deref(),
    ) else {
        return fail("host-attempt-context-missing");
    };
    let mut signals = options
        .task_signals
        .clone()
        .unwrap_or(crate::model_tier::TaskSignals {
            phase: args.phase,
            prior_failed_attempts: 0,
            implement: None,
            test: None,
        });
    signals.phase = args.phase;
    signals.prior_failed_attempts = signals
        .prior_failed_attempts
        .max(options.failure_history.len());
    let decision = match crate::model_tier::compute_tier(&signals).and_then(|decision| {
        crate::model_tier::apply_override(
            decision,
            args.phase,
            options.tier_override,
            options.override_reason.as_deref(),
        )
    }) {
        Ok(decision) => decision,
        Err(_) => return fail("host-attempt-model-policy-invalid"),
    };
    // An unoverridden finalize-review inherits the host model and never reads the model map,
    // so a missing or malformed map cannot block it.
    let explicit_route = if let Some(request) = options.one_shot_route.as_ref() {
        let Some(capability) = options.host_route_capability.as_ref() else {
            return fail("host-attempt-model-policy-invalid");
        };
        if capability.host != state.host {
            return fail("host-attempt-model-policy-invalid");
        }
        match crate::routing::resolve_one_shot_route(
            request,
            &crate::routing::RoutingTable::default(),
            Some(capability),
        ) {
            Ok(crate::routing::ResolvedOneShotRoute::Host(binding)) => Some(binding),
            _ => return fail("host-attempt-model-policy-invalid"),
        }
    } else {
        None
    };
    let inherits_finalize_review =
        args.phase == Phase::FinalizeReview && options.tier_override.is_none();
    let model = if let Some(binding) = explicit_route.as_ref() {
        crate::model_tier::ModelEffort {
            model: binding.route().model.clone(),
            effort: binding.route().effort.clone(),
            inherited: false,
        }
    } else if inherits_finalize_review {
        crate::model_tier::ModelEffort {
            model: "inherit".into(),
            effort: None,
            inherited: true,
        }
    } else {
        let model_map = match args.routing_path.as_ref() {
            Some(path) => crate::model_tier::HostModelMap::load(path),
            None => crate::model_tier::HostModelMap::load_default(),
        };
        let resolved = model_map.and_then(|map| {
            let model = map.resolve(&state.host, decision.tier)?;
            Ok((model, map.ignored_entry(&state.host, decision.tier)))
        });
        match resolved {
            Ok((model, ignored)) => {
                if let Some(detail) = ignored {
                    eprintln!(
                        "{}",
                        host_model_fallback_warning(
                            &state.host,
                            decision.tier.as_str(),
                            &detail,
                            &model
                        )
                    );
                }
                model
            }
            Err(_) => return fail("host-attempt-model-policy-invalid"),
        }
    };
    state.tier = Some(decision.tier.as_str().to_owned());
    state.tier_source = Some(decision.source.as_str().to_owned());
    state.override_reason = decision.override_reason;
    state.model = model.model;
    state.effort = model.effort;
    state.policy_applied = !model.inherited;
    if let Some(binding) = explicit_route.as_ref() {
        state.model_source = "explicit-one-shot".to_owned();
        state.route_digest = Some(binding.digest().to_owned());
    }
    state.prerequisite_refs = options.prerequisite_refs.clone();
    state.failure_history = options.failure_history.clone();
    if state.worktree != args.workdir
        || state.task != args.task
        || state.phase != args.phase.as_str()
        || state.spec_sha256 != format!("{:x}", sha2::Sha256::digest(spec.as_bytes()))
        || state
            .prompt_sha256
            .as_deref()
            .is_some_and(|hash| hash != format!("{:x}", sha2::Sha256::digest(snapshot)))
    {
        return fail("host-attempt-identity-invalid");
    }
    let Some((status_hash, diff_hash)) = host_worktree_fingerprint(&state.worktree, &state.prompt)
    else {
        return fail("host-attempt-open-publication-failed");
    };
    state.worktree_status_sha256 = Some(status_hash);
    state.worktree_diff_sha256 = Some(diff_hash);

    let _custody = match state.acquire_custody_lock_at(task_scope_dir) {
        Ok(lock) => lock,
        Err(_) => return fail("host-attempt-custody-mutex-failed"),
    };
    let owner = state.attempt_id.clone();
    let mut receipt = match state.receipt_path.as_deref() {
        Some(path) => {
            match crate::dispatch::prepare_receipt_path_with_owner(&state.worktree, path, &owner) {
                Ok(lease) => Some(lease),
                Err(_) => return fail("host-attempt-receipt-lease-failed"),
            }
        }
        None => return fail("host-attempt-receipt-required"),
    };
    let mut prompt_lease = match crate::dispatch::acquire_prompt_writer_lease(
        &state.worktree,
        &state.prompt,
        state.receipt_path.as_deref(),
        &owner,
    ) {
        Ok(lease) => lease,
        Err(_) => {
            let cleanup_failed = receipt
                .as_mut()
                .is_some_and(|lease| lease.release_checked().is_err());
            return fail(if cleanup_failed {
                "host-attempt-prompt-lease-failed+receipt-lease-cleanup-failed"
            } else {
                "host-attempt-prompt-lease-failed"
            });
        }
    };
    if let Some(lease) = receipt.as_mut() {
        lease.retain_lease();
    }
    prompt_lease.retain();

    let result = (|| -> Result<(), String> {
        atomic_host_write(&state.snapshot_path, snapshot)?;
        let spec_path = &state.spec_path;
        atomic_host_write(spec_path, spec.as_bytes())?;
        state.prompt_sha256 = Some(format!("{:x}", sha2::Sha256::digest(snapshot)));
        state.spec_sha256 = format!("{:x}", sha2::Sha256::digest(spec.as_bytes()));
        state.snapshot_sha256 = state.prompt_sha256.clone();
        state.log_path.parent().ok_or("invalid log path")?;
        state
            .write_once_at(task_scope_dir)
            .map_err(|e| e.to_string())?;
        let log = crate::dispatch::host_attempt_log_header(&state, "started", None);
        atomic_host_write(&state.log_path, log.as_bytes())?;
        Ok(())
    })();
    if result.is_err() {
        return fail("host-attempt-open-publication-failed");
    }
    for line in host_open_lines(
        &owner,
        state.tier.as_deref().unwrap_or("unknown"),
        &state.model,
        state.effort.as_deref(),
        options.prior_standard_failure,
    ) {
        emit_line(args.stdout_quiet, &line);
    }
    DispatchOutcome {
        exit_code: 0,
        terminal_state: None,
        session_id: None,
        log_path: Some(state.log_path),
        reason: None,
        evidence: AttemptEvidence {
            provider_started: Some(false),
            availability: crate::availability::Availability::Unknown { evidence: vec![] },
            receipt_snapshot: None,
            cleanup: CleanupDisposition::Retained,
            evidence_contract: crate::dispatch::EvidenceContract::V1,
            attempt_id: Some(owner),
            prompt_sha256: state.prompt_sha256,
            spec_sha256: Some(state.spec_sha256),
            commit: None,
            process: None,
            ownership: crate::dispatch::OwnershipVerdict::Owned,
            provider_session: None,
            worktree_observation: None,
        },
        quota: DispatchQuota::NotAttempted,
        usage: crate::dispatch::DispatchUsage::not_attempted(),
    }
}

/// Close a persisted host attempt after validating its identity and evidence.
#[allow(clippy::too_many_arguments)]
pub fn close_host_attempt(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    session_reference: &str,
    home: &Path,
    orchestrated_only: &[&str],
    placement: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    hooks: &HostAttemptCloseHooks,
) -> Result<String, HostAttemptCloseError> {
    let mut conservative =
        |bytes: &[u8]| placement(bytes).map_err(HostAttemptPlacementFailure::from);
    close_host_attempt_with_typed_placement(
        worktree,
        task_scope_dir,
        task_scope,
        attempt_id,
        expected_task,
        phase,
        host,
        session_reference,
        home,
        orchestrated_only,
        &mut conservative,
        hooks,
    )
}

pub fn close_host_attempt_with_typed_placement<E: Into<HostAttemptPlacementFailure>>(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    session_reference: &str,
    home: &Path,
    orchestrated_only: &[&str],
    placement: &mut dyn FnMut(&[u8]) -> Result<(), E>,
    hooks: &HostAttemptCloseHooks,
) -> Result<String, HostAttemptCloseError> {
    use crate::host_attempt_state::HostAttemptState;
    let expected_scope = worktree.join(".dev/pipeline");
    if !task_scope_dir.starts_with(&expected_scope)
        || task_scope_dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(HostAttemptCloseError::Manifest);
    }
    let manifest_path = HostAttemptState::manifest_path_for(task_scope_dir, attempt_id)
        .map_err(|_| HostAttemptCloseError::Manifest)?;
    let mut state = HostAttemptState::load(&manifest_path, attempt_id)
        .map_err(|_| HostAttemptCloseError::Manifest)?;
    state
        .matches_identity(worktree, expected_task, phase, host)
        .map_err(|_| HostAttemptCloseError::Identity)?;
    if state.task != task_scope {
        return Err(HostAttemptCloseError::Identity);
    }
    let custody = state
        .acquire_custody_lock_at(task_scope_dir)
        .map_err(|_| HostAttemptCloseError::Mutex)?;
    let claim = state
        .claim_close_at(task_scope_dir)
        .map_err(|_| HostAttemptCloseError::Claim)?;
    let mut placement_called = false;
    let mut cleanup_complete = false;
    let mut attached_receipt: Option<PreparedReceipt> = None;
    let mut attached_prompt: Option<crate::dispatch::PromptWriterLease> = None;
    let result = (|| {
        let receipt_path = state
            .receipt_path
            .as_deref()
            .ok_or(HostAttemptCloseError::Receipt)?;
        attached_receipt = Some(
            PreparedReceipt::reattach(worktree, receipt_path, attempt_id)
                .map_err(|_| HostAttemptCloseError::Lease)?,
        );
        attached_prompt = Some(
            crate::dispatch::PromptWriterLease::reattach(worktree, &state.prompt, attempt_id)
                .map_err(|_| HostAttemptCloseError::Lease)?,
        );
        let log =
            std::fs::read_to_string(&state.log_path).map_err(|_| HostAttemptCloseError::Log)?;
        if !log.lines().any(|line| line == "terminal_state:  started") {
            return Err(HostAttemptCloseError::Log);
        }
        // The typed cause is reported so an owner can repair a rejected close without
        // reading the host session record.
        let session_failure = |error: crate::host_session::HostSessionError| {
            eprintln!("gal pipeline: host session verification: {error}");
            HostAttemptCloseError::Session
        };
        let reference = crate::host_session::HostSessionRef::parse(session_reference)
            .map_err(session_failure)?;
        let verified = crate::host_session::verify(
            &reference,
            worktree,
            home,
            &state.started_at,
            attempt_id,
            phase,
            orchestrated_only,
        )
        .map_err(session_failure)?;
        if phase == "test" {
            let scope = red_proof_scope(&state.prompt).ok_or(HostAttemptCloseError::Cleanup)?;
            remove_red_proof_worktrees(worktree, scope, expected_task).map_err(|error| {
                eprintln!("red-proof cleanup failed: {error}");
                HostAttemptCloseError::Cleanup
            })?;
        }
        let prompt = std::fs::read(&state.prompt).map_err(|_| HostAttemptCloseError::Prompt)?;
        if Some(format!("{:x}", sha2::Sha256::digest(&prompt))) != state.prompt_sha256 {
            return Err(HostAttemptCloseError::Prompt);
        }
        let fingerprint_after = host_worktree_fingerprint(worktree, &state.prompt);
        if matches!(phase, "test" | "audit") {
            let changed = fingerprint_after
                .as_ref()
                .is_none_or(|(status_after, diff_after)| {
                    !crate::host_attempt_state::workdir_unchanged(
                        state.worktree_status_sha256.as_deref(),
                        Some(status_after),
                        state.worktree_diff_sha256.as_deref(),
                        Some(diff_after),
                    )
                });
            if changed {
                let changes = worktree_change_set(worktree, Some(&state.prompt));
                let text = crate::dispatch::host_attempt_log_header(
                    &state,
                    "workdir-changed",
                    Some(&verified.session_id),
                );
                let evidence = changes.map_or_else(
                    || "unavailable".to_owned(),
                    |paths| {
                        if paths.is_empty() {
                            "no changed paths available".to_owned()
                        } else {
                            paths.into_iter().collect::<Vec<_>>().join("\n")
                        }
                    },
                );
                let text = format!("{text}{evidence}\n");
                let _ = (hooks.publish_terminal)(&state.log_path, text.as_bytes());
                return Err(HostAttemptCloseError::WorkdirChanged);
            }
        }
        let (status_after, diff_after) =
            fingerprint_after.ok_or(HostAttemptCloseError::NoWriteback)?;
        if phase == "implement"
            && crate::host_attempt_state::workdir_unchanged(
                state.worktree_status_sha256.as_deref(),
                Some(&status_after),
                state.worktree_diff_sha256.as_deref(),
                Some(&diff_after),
            )
        {
            return Err(HostAttemptCloseError::NoWriteback);
        }
        let metadata =
            std::fs::metadata(receipt_path).map_err(|_| HostAttemptCloseError::Receipt)?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(HostAttemptCloseError::Receipt);
        }
        let receipt_bytes =
            std::fs::read(receipt_path).map_err(|_| HostAttemptCloseError::Receipt)?;
        let observed = crate::host_session::observed_model_policy(&verified);
        state.observed_model = observed.as_ref().map(|value| value.model.clone());
        state.observed_effort = observed.and_then(|value| value.effort);
        if state.policy_applied {
            let verification = if state.model_source == "explicit-one-shot" {
                crate::host_session::verify_explicit_model_policy(
                    &verified,
                    &state.model,
                    state.effort.as_deref(),
                )
            } else {
                crate::host_session::verify_model_policy(
                    &verified,
                    &state.model,
                    state.effort.as_deref(),
                )
            };
            if let Err(error) = verification {
                let (terminal, close_error) = match error {
                    crate::host_session::HostSessionError::MissingModelEvidence => (
                        "host-session-invalid",
                        HostAttemptCloseError::ModelEvidenceMissing,
                    ),
                    crate::host_session::HostSessionError::ModelMismatch
                    | crate::host_session::HostSessionError::EffortMismatch => (
                        "model-tier-mismatch",
                        HostAttemptCloseError::ModelTierMismatch,
                    ),
                    _ => ("host-session-invalid", HostAttemptCloseError::Session),
                };
                let text = crate::dispatch::host_attempt_log_header(
                    &state,
                    terminal,
                    Some(&verified.session_id),
                );
                let _ = (hooks.publish_terminal)(&state.log_path, text.as_bytes());
                return Err(close_error);
            }
        }
        (hooks.boundary)(HostAttemptCloseBoundary::Placement);
        placement_called = true;
        placement(&receipt_bytes).map_err(|failure| {
            let failure = failure.into();
            eprintln!("gal pipeline: host receipt placement: {}", failure.cause);
            placement_called = failure.outcome == HostAttemptPlacementOutcome::MayHaveWritten;
            HostAttemptCloseError::Placement(failure)
        })?;
        let terminal = crate::dispatch::host_attempt_log_header(
            &state,
            "completed",
            Some(&verified.session_id),
        );
        (hooks.boundary)(HostAttemptCloseBoundary::Publication);
        (hooks.publish_terminal)(&state.log_path, terminal.as_bytes())
            .map_err(|_| HostAttemptCloseError::PlacedNotPublished)?;
        (hooks.boundary)(HostAttemptCloseBoundary::PreCleanup);
        (hooks.before_cleanup)().map_err(|_| HostAttemptCloseError::Cleanup)?;
        attached_receipt
            .as_mut()
            .expect("reattached above")
            .release_reattached_checked()
            .map_err(|_| HostAttemptCloseError::Cleanup)?;
        attached_prompt
            .as_mut()
            .expect("reattached above")
            .release_confirmed()
            .map_err(|_| HostAttemptCloseError::Cleanup)?;
        for artifact in [&state.snapshot_path, &state.spec_path] {
            match std::fs::remove_file(artifact) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(HostAttemptCloseError::Cleanup),
            }
        }
        cleanup_complete = true;
        Ok(verified.session_id)
    })();
    if cleanup_complete || !placement_called {
        let _ = std::fs::remove_dir(claim);
    }
    drop(custody);
    result
}

/// Abandon a host attempt after its owner has confirmed that its writer stopped.
/// Existing claims are recoverable only while this process owns the stable mutex.
pub fn abandon_host_attempt(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    hooks: &HostAttemptAbandonHooks,
) -> Result<(), HostAttemptAbandonError> {
    abandon_host_attempt_with_recovery(
        worktree,
        task_scope_dir,
        task_scope,
        attempt_id,
        expected_task,
        phase,
        host,
        None,
        hooks,
    )
}

#[allow(clippy::too_many_arguments)]
fn abandon_host_attempt_with_recovery(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    orphan_request: Option<&OrdinaryHostAbandonRequest>,
    hooks: &HostAttemptAbandonHooks,
) -> Result<(), HostAttemptAbandonError> {
    use crate::host_attempt_state::{HostAttemptState, HostTerminalState};

    if let Some(request) = orphan_request {
        validate_ordinary_host_request_paths(request)?;
    }

    let expected_scope = worktree.join(".dev/pipeline");
    if !task_scope_dir.starts_with(&expected_scope)
        || task_scope_dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(HostAttemptAbandonError::Manifest);
    }
    let manifest_path = HostAttemptState::manifest_path_for(task_scope_dir, attempt_id)
        .map_err(|_| HostAttemptAbandonError::Manifest)?;
    if orphan_request.is_some() {
        reject_recovery_links(&manifest_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        match std::fs::symlink_metadata(&manifest_path) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {}
            _ => return Err(HostAttemptAbandonError::Manifest),
        }
    }
    let state = HostAttemptState::load(&manifest_path, attempt_id)
        .map_err(|_| HostAttemptAbandonError::Manifest)?;
    state
        .matches_identity(worktree, expected_task, phase, host)
        .map_err(|_| HostAttemptAbandonError::Identity)?;
    if state.task != task_scope {
        return Err(HostAttemptAbandonError::Identity);
    }
    let orphan_receipt = if let Some(request) = orphan_request {
        if state.mode != "host-subagent" {
            return Err(HostAttemptAbandonError::Identity);
        }
        reject_recovery_links(&state.prompt).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if state
            .prompt
            .canonicalize()
            .map_err(|_| HostAttemptAbandonError::Identity)?
            != request
                .prompt
                .canonicalize()
                .map_err(|_| HostAttemptAbandonError::Identity)?
        {
            return Err(HostAttemptAbandonError::Identity);
        }
        let Some(recorded_receipt) = state.receipt_path.as_deref() else {
            return Err(HostAttemptAbandonError::Identity);
        };
        let resolved_receipt = resolve_under_worktree(&state.worktree, recorded_receipt);
        reject_recovery_links(&resolved_receipt).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if normalize_recovery_path(&resolved_receipt) != normalize_recovery_path(&request.receipt) {
            return Err(HostAttemptAbandonError::Identity);
        }
        if state.profile == "codex_stop_v1" {
            return Err(HostAttemptAbandonError::CoordinatorOwned);
        }
        ensure_coordinator_absent(task_scope_dir)?;
        let custody_path = HostAttemptState::custody_lock_path_for(task_scope_dir, attempt_id)
            .map_err(|_| HostAttemptAbandonError::Manifest)?;
        reject_recovery_links(&custody_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        Some(resolved_receipt)
    } else {
        if state.profile == "codex_stop_v1" {
            return Err(HostAttemptAbandonError::CoordinatorOwned);
        }
        None
    };

    let _custody = state
        .acquire_custody_lock_at(task_scope_dir)
        .map_err(|_| HostAttemptAbandonError::Mutex)?;
    let claim = manifest_path.with_extension("close-claim");
    let claim_was_present = if orphan_request.is_some() {
        reject_recovery_links(&claim).map_err(|_| HostAttemptAbandonError::Claim)?;
        match std::fs::symlink_metadata(&claim) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&claim).map_err(|_| HostAttemptAbandonError::Claim)?;
                false
            }
            _ => return Err(HostAttemptAbandonError::Claim),
        }
    } else {
        match std::fs::symlink_metadata(&claim) {
            Ok(metadata) => {
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(HostAttemptAbandonError::Claim);
                }
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&claim).map_err(|_| HostAttemptAbandonError::Claim)?;
                false
            }
            Err(_) => return Err(HostAttemptAbandonError::Claim),
        }
    };
    (hooks.boundary)(HostAttemptAbandonBoundary::ClaimCreated);

    let mut may_have_written = false;
    let mut receipt_lease: Option<crate::dispatch::PreparedReceipt> = None;
    let mut prompt_lease: Option<crate::dispatch::PromptWriterLease> = None;
    let mut orphan_rollback: Option<(bool, bool, String)> = None;
    let result = (|| {
        let (terminal, cleanup_terminal) = if let (Some(request), Some(state_receipt)) =
            (orphan_request, orphan_receipt.as_deref())
        {
            verify_orphan_preconditions(
                request,
                &state,
                task_scope_dir,
                &manifest_path,
                &claim,
                state_receipt,
            )?;
            let acquired = crate::dispatch::acquire_orphan_host_leases_same_owner(
                &state.worktree,
                &state.prompt,
                state_receipt,
                &state.attempt_id,
            )
            .map_err(|_| HostAttemptAbandonError::Lease)?;
            orphan_rollback = Some((
                acquired.prompt_created,
                acquired.receipt_created,
                acquired.owner_token,
            ));
            receipt_lease = Some(acquired.receipt);
            prompt_lease = Some(acquired.prompt);
            (hooks.boundary)(HostAttemptAbandonBoundary::OrphanLeasesAcquired);
            verify_orphan_preconditions(
                request,
                &state,
                task_scope_dir,
                &manifest_path,
                &claim,
                state_receipt,
            )?;
            (None, false)
        } else {
            let terminal = read_host_terminal(&state.log_path)?;
            let cleanup_terminal = matches!(
                terminal,
                Some(HostTerminalState::Completed | HostTerminalState::Abandoned)
            );

            receipt_lease = attach_receipt_lease(worktree, &state)?;
            prompt_lease = attach_prompt_lease(worktree, &state)?;
            validate_cleanup_artifacts(&state)?;

            if !cleanup_terminal && (receipt_lease.is_none() || prompt_lease.is_none()) {
                return Err(HostAttemptAbandonError::Lease);
            }
            (terminal, cleanup_terminal)
        };

        if phase == "test" {
            let scope = red_proof_scope(&state.prompt).ok_or(HostAttemptAbandonError::Cleanup)?;
            remove_red_proof_worktrees(worktree, scope, expected_task).map_err(|error| {
                eprintln!("red-proof cleanup failed: {error}");
                HostAttemptAbandonError::Cleanup
            })?;
        }

        if !cleanup_terminal {
            validate_snapshot(&state)?;
            validate_spec(&state)?;
            // From this point an I/O error can follow a partial prompt replacement.
            may_have_written = true;
            (hooks.boundary)(HostAttemptAbandonBoundary::Restore);
            let snapshot = std::fs::read(&state.snapshot_path)
                .map_err(|_| HostAttemptAbandonError::Snapshot)?;
            (hooks.restore)(&state.prompt, &snapshot)
                .map_err(|_| HostAttemptAbandonError::Restore)?;
            (hooks.validate_after_restore)().map_err(|_| HostAttemptAbandonError::Validation)?;
            (hooks.boundary)(HostAttemptAbandonBoundary::Restored);
            (hooks.boundary)(HostAttemptAbandonBoundary::Publication);
            let prior = terminal.map_or("started", HostTerminalState::as_str);
            let log = crate::dispatch::host_attempt_log_header(&state, "abandoned", None).replacen(
                "terminal_state:  abandoned",
                &format!("terminal_state:  abandoned\nprior_terminal_state: {prior}"),
                1,
            );
            (hooks.publish_terminal)(&state.log_path, log.as_bytes())
                .map_err(|_| HostAttemptAbandonError::Publish)?;
            (hooks.boundary)(HostAttemptAbandonBoundary::Published);
        }

        (hooks.boundary)(HostAttemptAbandonBoundary::Cleanup);
        (hooks.before_cleanup)().map_err(|_| HostAttemptAbandonError::Cleanup)?;
        // Cleanup may partially remove owned artifacts before returning an error.
        may_have_written = true;
        if let Some(lease) = receipt_lease.as_mut() {
            lease
                .release_reattached_checked()
                .map_err(|_| HostAttemptAbandonError::Cleanup)?;
            (hooks.boundary)(HostAttemptAbandonBoundary::PartialCleanup);
            (hooks.after_first_cleanup)().map_err(|_| HostAttemptAbandonError::Cleanup)?;
        }
        if let Some(lease) = prompt_lease.as_mut() {
            lease
                .release_confirmed()
                .map_err(|_| HostAttemptAbandonError::Cleanup)?;
        }
        remove_if_present(&state.snapshot_path)?;
        remove_if_present(&state.spec_path)?;
        std::fs::remove_dir(&claim).map_err(|_| HostAttemptAbandonError::Cleanup)?;
        Ok(())
    })();

    if result.is_err() && !may_have_written {
        if let Some((prompt_created, receipt_created, owner_token)) = orphan_rollback {
            if receipt_created {
                if let Some(lease) = receipt_lease.as_mut() {
                    let _ = lease.release_owned_checked(&owner_token);
                }
            }
            if prompt_created {
                if let Some(lease) = prompt_lease.as_mut() {
                    let _ = lease.release_confirmed();
                }
            }
        }
        if !claim_was_present {
            let _ = std::fs::remove_dir(&claim);
        }
    }
    result
}

pub struct OrdinaryHostAbandonRequest {
    worktree: PathBuf,
    raw_worktree: PathBuf,
    task_scope_dir: PathBuf,
    raw_prompt: PathBuf,
    prompt: PathBuf,
    task_scope: String,
    attempt_id: String,
    expected_task: String,
    phase: String,
    host: String,
    receipt: PathBuf,
    recover_missing_leases: bool,
}

impl OrdinaryHostAbandonRequest {
    #[allow(
        clippy::too_many_arguments,
        reason = "Keep raw paths, resolved paths, and attempt identity explicit at the recovery call site."
    )]
    pub fn new(
        worktree: &Path,
        raw_worktree: &Path,
        task_scope_dir: &Path,
        raw_prompt: &Path,
        prompt: &Path,
        task_scope: &str,
        attempt_id: &str,
        expected_task: &str,
        phase: &str,
        host: &str,
        receipt: &Path,
    ) -> Self {
        Self {
            worktree: worktree.to_path_buf(),
            raw_worktree: raw_worktree.to_path_buf(),
            task_scope_dir: task_scope_dir.to_path_buf(),
            raw_prompt: raw_prompt.to_path_buf(),
            prompt: prompt.to_path_buf(),
            task_scope: task_scope.to_owned(),
            attempt_id: attempt_id.to_owned(),
            expected_task: expected_task.to_owned(),
            phase: phase.to_owned(),
            host: host.to_owned(),
            receipt: receipt.to_path_buf(),
            recover_missing_leases: false,
        }
    }

    pub fn with_missing_lease_recovery(mut self) -> Self {
        self.recover_missing_leases = true;
        self
    }
}

pub fn abandon_ordinary_host_attempt(
    request: &OrdinaryHostAbandonRequest,
    hooks: &HostAttemptAbandonHooks,
) -> Result<(), HostAttemptAbandonError> {
    use crate::host_attempt_state::HostAttemptState;

    let expected_scope = request.worktree.join(".dev/pipeline");
    if !request.task_scope_dir.starts_with(&expected_scope)
        || request
            .task_scope_dir
            .file_name()
            .and_then(|value| value.to_str())
            != Some(request.task_scope.as_str())
        || request
            .task_scope_dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(HostAttemptAbandonError::Manifest);
    }
    let manifest =
        HostAttemptState::manifest_path_for(&request.task_scope_dir, &request.attempt_id)
            .map_err(|_| HostAttemptAbandonError::Manifest)?;
    match std::fs::symlink_metadata(&manifest) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(HostAttemptAbandonError::Manifest);
            }
            return abandon_host_attempt_with_recovery(
                &request.worktree,
                &request.task_scope_dir,
                &request.task_scope,
                &request.attempt_id,
                &request.expected_task,
                &request.phase,
                &request.host,
                request.recover_missing_leases.then_some(request),
                hooks,
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if request.recover_missing_leases {
                return Err(HostAttemptAbandonError::Manifest);
            }
        }
        Err(_) => return Err(HostAttemptAbandonError::Manifest),
    }
    validate_ordinary_host_request_paths(request)?;
    if !legacy_host_attempt_id(&request.attempt_id) {
        return Err(HostAttemptAbandonError::Identity);
    }
    let deterministic_receipt = request.task_scope_dir.join(format!(
        "{}-{}.receipt.md",
        request.expected_task, request.phase
    ));
    if normalize_recovery_path(&request.receipt) != normalize_recovery_path(&deterministic_receipt)
    {
        return Err(HostAttemptAbandonError::Identity);
    }
    let custody_path =
        HostAttemptState::custody_lock_path_for(&request.task_scope_dir, &request.attempt_id)
            .map_err(|_| HostAttemptAbandonError::Manifest)?;
    reject_recovery_links(&custody_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    let _custody =
        HostAttemptState::acquire_custody_lock_for(&request.task_scope_dir, &request.attempt_id)
            .map_err(|_| HostAttemptAbandonError::Mutex)?;
    for path in [
        &manifest,
        &manifest.with_extension("close-claim"),
        &request
            .task_scope_dir
            .join("host-attempts")
            .join(format!("{}.log.md", request.attempt_id)),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join("coordinator.json"),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join(".coordinator-revision-lock"),
        &request.receipt,
    ] {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::Claim),
        }
    }
    let leases = crate::dispatch::validate_ordinary_host_leases(
        &request.worktree,
        &request.prompt,
        &request.receipt,
        &request.attempt_id,
    )
    .map_err(|_| HostAttemptAbandonError::Lease)?;
    match std::fs::symlink_metadata(&manifest) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(HostAttemptAbandonError::Manifest),
    }
    for path in [
        &manifest,
        &manifest.with_extension("close-claim"),
        &request
            .task_scope_dir
            .join("host-attempts")
            .join(format!("{}.log.md", request.attempt_id)),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join("coordinator.json"),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join(".coordinator-revision-lock"),
        &request.receipt,
    ] {
        reject_recovery_links(path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::Claim),
        }
    }
    crate::dispatch::release_ordinary_host_leases(leases)
        .map_err(|_| HostAttemptAbandonError::Cleanup)
}

fn legacy_host_attempt_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("host_") else {
        return false;
    };
    let Some((pid, nanos)) = rest.split_once('_') else {
        return false;
    };
    !pid.is_empty()
        && !nanos.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && nanos.bytes().all(|byte| byte.is_ascii_digit())
        && pid.parse::<u32>().is_ok_and(|value| value > 0)
        && nanos.parse::<u128>().is_ok_and(|value| value > 0)
}

fn normalize_recovery_path(path: &Path) -> PathBuf {
    let mut path = crate::dispatch::normalize_lexical(path);
    #[cfg(windows)]
    if let Some(rendered) = path.to_str().and_then(|value| value.strip_prefix(r"\\?\")) {
        path = PathBuf::from(rendered);
    }
    path
}

fn reject_recovery_links(path: &Path) -> std::io::Result<()> {
    if path.is_absolute() {
        return reject_recovery_link_ancestors(path, None);
    }
    if path.has_root()
        || matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        )
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "recovery path must be absolute or relative to the current directory",
        ));
    }
    let cwd = std::env::current_dir()?;
    reject_recovery_link_ancestors(&cwd, None)?;
    reject_recovery_link_ancestors(path, Some(&cwd))
}

fn reject_recovery_link_ancestors(path: &Path, cwd: Option<&Path>) -> std::io::Result<()> {
    // A trailing separator can make symlink_metadata follow a directory link.
    let mut components: Vec<_> = path
        .components()
        .as_path()
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .collect();
    components.reverse();
    for component in components {
        // Join each ancestor separately so an ensuing `..` cannot hide a link.
        let absolute_component;
        let component = if let Some(cwd) = cwd {
            absolute_component = cwd.join(component);
            &absolute_component
        } else {
            component
        };
        match std::fs::symlink_metadata(component) {
            Ok(metadata) => {
                #[cfg(windows)]
                let link = {
                    use std::os::windows::fs::MetadataExt;
                    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let link = metadata.file_type().is_symlink();
                if link {
                    return Err(std::io::Error::other("link-like path component"));
                }
            }
            // Windows can resolve `..` after a missing component.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn validate_ordinary_host_request_paths(
    request: &OrdinaryHostAbandonRequest,
) -> Result<(), HostAttemptAbandonError> {
    for path in [
        &request.raw_worktree,
        &request.worktree,
        &request.task_scope_dir,
        &request.raw_prompt,
        &request.prompt,
        &request.receipt,
    ] {
        reject_recovery_links(path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    }
    let canonical_worktree = request
        .raw_worktree
        .canonicalize()
        .map_err(|_| HostAttemptAbandonError::Identity)?;
    let canonical_prompt = request
        .raw_prompt
        .canonicalize()
        .map_err(|_| HostAttemptAbandonError::Identity)?;
    if canonical_worktree
        != request
            .worktree
            .canonicalize()
            .map_err(|_| HostAttemptAbandonError::Identity)?
        || canonical_prompt
            != request
                .prompt
                .canonicalize()
                .map_err(|_| HostAttemptAbandonError::Identity)?
        || request.task_scope != request.expected_task
    {
        return Err(HostAttemptAbandonError::Identity);
    }
    Ok(())
}

fn resolve_under_worktree(worktree: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        worktree.join(path)
    }
}

fn ensure_coordinator_absent(task_scope_dir: &Path) -> Result<(), HostAttemptAbandonError> {
    let plan_scope_dir = task_scope_dir
        .parent()
        .ok_or(HostAttemptAbandonError::Manifest)?;
    for name in ["coordinator.json", ".coordinator-revision-lock"] {
        let path = plan_scope_dir.join(name);
        reject_recovery_links(&path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::CoordinatorOwned),
        }
    }
    Ok(())
}

fn parse_attempt_timestamp_millis(value: &str) -> Option<u128> {
    let secs = crate::host_session::epoch_seconds(value).ok()? as u128;
    if value.len() == 24 && value.as_bytes()[19] == b'.' && value.as_bytes()[23] == b'Z' {
        let millis: u128 = value[20..23].parse().ok()?;
        Some(secs * 1000 + millis)
    } else {
        Some(secs * 1000)
    }
}

fn parse_complete_host_log_header(
    log_path: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<String, HostAttemptAbandonError> {
    reject_recovery_links(log_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    let log = std::fs::read_to_string(log_path).map_err(|_| HostAttemptAbandonError::Log)?;
    let mut lines = log.lines();
    if lines.next() != Some("GAL-DISPATCH-LOG v1") {
        return Err(HostAttemptAbandonError::Log);
    }
    let mut header = std::collections::BTreeMap::new();
    let mut header_ended = false;
    for line in lines {
        if line == "---STDOUT---" {
            header_ended = true;
            break;
        }
        let (key, value) = line.split_once(':').ok_or(HostAttemptAbandonError::Log)?;
        if header.insert(key, value.trim()).is_some() {
            return Err(HostAttemptAbandonError::Log);
        }
    }
    if !header_ended {
        return Err(HostAttemptAbandonError::Log);
    }
    for (key, expected) in [
        ("attempt_id", state.attempt_id.as_str()),
        ("executor", "host-subagent"),
        ("host", state.host.as_str()),
        ("task_id", state.task.as_str()),
        ("phase", state.phase.as_str()),
        ("timestamp_start", state.started_at.as_str()),
    ] {
        if header.get(key).copied() != Some(expected) {
            return Err(HostAttemptAbandonError::Log);
        }
    }
    header
        .get("terminal_state")
        .copied()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or(HostAttemptAbandonError::Log)
}

fn verify_same_task_attempts_clear(
    task_scope_dir: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    use crate::host_attempt_state::{HostAttemptState, HostTerminalState};

    let attempts_dir = task_scope_dir.join("host-attempts");
    reject_recovery_links(&attempts_dir).map_err(|_| HostAttemptAbandonError::Manifest)?;
    let self_started_ms = parse_attempt_timestamp_millis(&state.started_at)
        .ok_or(HostAttemptAbandonError::Manifest)?;
    let entries =
        std::fs::read_dir(&attempts_dir).map_err(|_| HostAttemptAbandonError::Manifest)?;
    for entry in entries {
        let entry = entry.map_err(|_| HostAttemptAbandonError::Manifest)?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        reject_recovery_links(&path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(HostAttemptAbandonError::Manifest);
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            return Err(HostAttemptAbandonError::Manifest);
        };
        if stem == state.attempt_id {
            continue;
        }
        let other =
            HostAttemptState::load(&path, stem).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if other.worktree != state.worktree || other.task != state.task {
            return Err(HostAttemptAbandonError::Manifest);
        }
        let other_started_ms = parse_attempt_timestamp_millis(&other.started_at)
            .ok_or(HostAttemptAbandonError::Manifest)?;
        if other_started_ms > self_started_ms {
            return Err(HostAttemptAbandonError::LaterOrUnfinishedAttempt);
        }
        let other_log = resolve_under_worktree(&other.worktree, &other.log_path);
        let Ok(other_terminal) = parse_complete_host_log_header(&other_log, &other) else {
            return Err(HostAttemptAbandonError::LaterOrUnfinishedAttempt);
        };
        if !matches!(
            HostTerminalState::parse(&other_terminal),
            Some(HostTerminalState::Completed | HostTerminalState::Abandoned)
        ) {
            return Err(HostAttemptAbandonError::LaterOrUnfinishedAttempt);
        }
    }
    Ok(())
}

fn verify_orphan_preconditions(
    request: &OrdinaryHostAbandonRequest,
    state: &crate::host_attempt_state::HostAttemptState,
    task_scope_dir: &Path,
    manifest_path: &Path,
    claim: &Path,
    state_receipt: &Path,
) -> Result<(), HostAttemptAbandonError> {
    validate_ordinary_host_request_paths(request)?;
    ensure_coordinator_absent(task_scope_dir)?;
    let custody_path = crate::host_attempt_state::HostAttemptState::custody_lock_path_for(
        task_scope_dir,
        &state.attempt_id,
    )
    .map_err(|_| HostAttemptAbandonError::Manifest)?;
    let lease_root = state.worktree.join(LEASE_ROOT);
    let prompt_writers_dir = lease_root.join("prompt-writers");
    for path in [
        &state.worktree,
        &state.prompt,
        &state.snapshot_path,
        &state.spec_path,
        &state.log_path,
        state_receipt,
        manifest_path,
        &custody_path,
        claim,
        &lease_root,
        &prompt_writers_dir,
    ] {
        reject_recovery_links(path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    }

    let terminal = parse_complete_host_log_header(&state.log_path, state)?;
    if terminal != "started" {
        return Err(HostAttemptAbandonError::Log);
    }

    verify_same_task_attempts_clear(task_scope_dir, state)?;

    validate_snapshot(state)?;
    validate_spec(state)?;

    for receipt_path in [state_receipt, request.receipt.as_path()] {
        match std::fs::symlink_metadata(receipt_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::ExistingReceipt),
        }
    }

    let prompt_bytes =
        std::fs::read(&state.prompt).map_err(|_| HostAttemptAbandonError::PromptMismatch)?;
    let snapshot_bytes =
        std::fs::read(&state.snapshot_path).map_err(|_| HostAttemptAbandonError::Snapshot)?;
    if prompt_bytes != snapshot_bytes {
        return Err(HostAttemptAbandonError::PromptMismatch);
    }

    Ok(())
}

fn read_host_terminal(
    path: &Path,
) -> Result<Option<crate::host_attempt_state::HostTerminalState>, HostAttemptAbandonError> {
    let log = std::fs::read_to_string(path).map_err(|_| HostAttemptAbandonError::Log)?;
    for line in log.lines() {
        if let Some(value) = line.strip_prefix("terminal_state:  ") {
            if value == "started" {
                return Ok(None);
            }
            return crate::host_attempt_state::HostTerminalState::parse(value)
                .map(Some)
                .ok_or(HostAttemptAbandonError::Log);
        }
    }
    Err(HostAttemptAbandonError::Log)
}

fn attach_receipt_lease(
    worktree: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<Option<crate::dispatch::PreparedReceipt>, HostAttemptAbandonError> {
    let Some(path) = state.receipt_path.as_deref() else {
        return Ok(None);
    };
    match crate::dispatch::PreparedReceipt::reattach(worktree, path, &state.attempt_id) {
        Ok(lease) => Ok(Some(lease)),
        Err(crate::dispatch::DispatchError::LeaseMissing) => Ok(None),
        Err(_) => Err(HostAttemptAbandonError::Lease),
    }
}

fn attach_prompt_lease(
    worktree: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<Option<crate::dispatch::PromptWriterLease>, HostAttemptAbandonError> {
    match crate::dispatch::PromptWriterLease::reattach(worktree, &state.prompt, &state.attempt_id) {
        Ok(lease) => Ok(Some(lease)),
        Err(crate::dispatch::DispatchError::LeaseMissing) => Ok(None),
        Err(_) => Err(HostAttemptAbandonError::Lease),
    }
}

fn validate_snapshot(
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    let bytes =
        std::fs::read(&state.snapshot_path).map_err(|_| HostAttemptAbandonError::Snapshot)?;
    let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
    if state.snapshot_sha256.as_deref() != Some(digest.as_str())
        || state.prompt_sha256.as_deref() != Some(digest.as_str())
    {
        return Err(HostAttemptAbandonError::Snapshot);
    }
    Ok(())
}

fn validate_spec(
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    let bytes = std::fs::read(&state.spec_path).map_err(|_| HostAttemptAbandonError::Snapshot)?;
    if format!("{:x}", sha2::Sha256::digest(&bytes)) != state.spec_sha256 {
        return Err(HostAttemptAbandonError::Snapshot);
    }
    Ok(())
}

fn validate_cleanup_artifacts(
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    for (path, expected) in [
        (&state.snapshot_path, state.snapshot_sha256.as_deref()),
        (&state.spec_path, Some(state.spec_sha256.as_str())),
    ] {
        match std::fs::read(path) {
            Ok(bytes) => {
                let digest = format!("{:x}", sha2::Sha256::digest(bytes));
                if expected != Some(digest.as_str()) {
                    return Err(HostAttemptAbandonError::Ownership);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(HostAttemptAbandonError::Snapshot),
        }
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), HostAttemptAbandonError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(HostAttemptAbandonError::Cleanup),
    }
}

pub struct HostAttemptAbandonHooks {
    pub publish_terminal: std::sync::Arc<dyn Fn(&Path, &[u8]) -> Result<(), String> + Send + Sync>,
    pub restore: std::sync::Arc<dyn Fn(&Path, &[u8]) -> Result<(), String> + Send + Sync>,
    pub validate_after_restore: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub before_cleanup: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub after_first_cleanup: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub boundary: std::sync::Arc<dyn Fn(HostAttemptAbandonBoundary) + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAttemptAbandonBoundary {
    ClaimCreated,
    OrphanLeasesAcquired,
    Restore,
    Restored,
    Publication,
    Published,
    Cleanup,
    PartialCleanup,
}

impl Default for HostAttemptAbandonHooks {
    fn default() -> Self {
        Self {
            publish_terminal: std::sync::Arc::new(|path, bytes| atomic_host_write(path, bytes)),
            restore: std::sync::Arc::new(|path, bytes| atomic_host_write(path, bytes)),
            validate_after_restore: std::sync::Arc::new(|| Ok(())),
            before_cleanup: std::sync::Arc::new(|| Ok(())),
            after_first_cleanup: std::sync::Arc::new(|| Ok(())),
            boundary: std::sync::Arc::new(|_| {}),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HostAttemptAbandonError {
    #[error("host attempt manifest could not be loaded")]
    Manifest,
    #[error("host attempt identity does not match")]
    Identity,
    #[error("host attempt custody mutex is held or unavailable")]
    Mutex,
    #[error("host attempt claim is invalid or unavailable")]
    Claim,
    #[error("a later or unfinished host attempt exists for this task")]
    LaterOrUnfinishedAttempt,
    #[error("host attempt prompt does not match original snapshot")]
    PromptMismatch,
    #[error("host attempt receipt already exists")]
    ExistingReceipt,
    #[error("coordinator-owned host attempts cannot be abandoned")]
    CoordinatorOwned,
    #[error("host attempt log is missing or malformed")]
    Log,
    #[error("host attempt lease ownership validation failed")]
    Lease,
    #[error("host attempt artifact ownership does not match recorded digests")]
    Ownership,
    #[error("host attempt snapshot or spec validation failed")]
    Snapshot,
    #[error("host attempt snapshot restoration failed")]
    Restore,
    #[error("host attempt validation failed after a possible prompt write")]
    Validation,
    #[error("host attempt abandoned publication failed")]
    Publish,
    #[error("host attempt cleanup failed")]
    Cleanup,
}

/// Injectable close boundary operations. Defaults use the production atomic
/// publisher and allow the real lease cleanup to run.
pub struct HostAttemptCloseHooks {
    pub publish_terminal: fn(&Path, &[u8]) -> Result<(), String>,
    pub before_cleanup: fn() -> Result<(), String>,
    pub boundary: std::sync::Arc<dyn Fn(HostAttemptCloseBoundary) + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAttemptCloseBoundary {
    Placement,
    Publication,
    PreCleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAttemptPlacementOutcome {
    RejectedBeforeWrite,
    MayHaveWritten,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAttemptPlacementFailure {
    pub cause: String,
    pub outcome: HostAttemptPlacementOutcome,
}

impl From<String> for HostAttemptPlacementFailure {
    fn from(cause: String) -> Self {
        Self {
            cause,
            outcome: HostAttemptPlacementOutcome::MayHaveWritten,
        }
    }
}

impl From<&str> for HostAttemptPlacementFailure {
    fn from(cause: &str) -> Self {
        cause.to_owned().into()
    }
}

impl Default for HostAttemptCloseHooks {
    fn default() -> Self {
        Self {
            publish_terminal: |path, bytes| atomic_host_write(path, bytes),
            before_cleanup: || Ok(()),
            boundary: std::sync::Arc::new(|_| {}),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HostAttemptCloseError {
    #[error("host attempt manifest could not be loaded")]
    Manifest,
    #[error("host attempt identity does not match")]
    Identity,
    #[error("host attempt close claim failed")]
    Claim,
    #[error("host attempt custody mutex is held or unavailable")]
    Mutex,
    #[error("host attempt lease validation failed")]
    Lease,
    #[error("host attempt log is not started")]
    Log,
    #[error("host session verification failed")]
    Session,
    #[error("host session has no model evidence")]
    ModelEvidenceMissing,
    #[error("host session model or effort does not match the selected tier")]
    ModelTierMismatch,
    #[error("host attempt prompt digest changed")]
    Prompt,
    #[error("host attempt has no worktree changes")]
    NoWriteback,
    #[error("test or audit changed the assigned workdir")]
    WorkdirChanged,
    #[error("host attempt receipt is missing or empty")]
    Receipt,
    #[error("receipt placement failed: {}", .0.cause)]
    Placement(HostAttemptPlacementFailure),
    #[error("host attempt terminal log publication failed")]
    Publish,
    #[error("receipt was placed but terminal evidence was not published")]
    PlacedNotPublished,
    #[error("host attempt lease cleanup failed")]
    Cleanup,
}

pub(crate) fn worktree_change_set(
    worktree: &Path,
    prompt: Option<&Path>,
) -> Option<std::collections::BTreeSet<String>> {
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(worktree)
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let prompt_relative = prompt
        .and_then(|path| path.strip_prefix(worktree).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    Some(
        String::from_utf8_lossy(&status.stdout)
            .lines()
            .filter_map(|line| {
                let path = line.get(3..)?.trim_matches('"').replace('\\', "/");
                (!path.starts_with(".dev/pipeline/")
                    && prompt_relative.as_deref() != Some(path.as_str()))
                .then_some(path)
            })
            .collect(),
    )
}

fn host_worktree_fingerprint(worktree: &Path, prompt: &Path) -> Option<(String, String)> {
    let prompt_relative = prompt
        .strip_prefix(worktree)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(worktree)
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let filtered: Vec<u8> = String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|line| {
            let path = line
                .get(3..)
                .unwrap_or("")
                .trim_matches('"')
                .replace('\\', "/");
            !path.starts_with(".dev/pipeline/") && path != prompt_relative
        })
        .flat_map(|line| [line.as_bytes(), b"\n"].concat())
        .collect();
    let diff = std::process::Command::new("git")
        .args(["diff", "HEAD", "--", ".", ":(exclude).dev/pipeline/**"])
        .arg(format!(":(exclude){prompt_relative}"))
        .current_dir(worktree)
        .output()
        .ok()?;
    if !diff.status.success() {
        return None;
    }
    Some((
        format!("{:x}", sha2::Sha256::digest(filtered)),
        format!("{:x}", sha2::Sha256::digest(diff.stdout)),
    ))
}

fn atomic_host_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("invalid host evidence path")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temporary = parent.join(format!(
        ".host-attempt-{}-{}.tmp",
        std::process::id(),
        REMOTE_RECEIPT_LEASE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(&temporary, path).map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        e.to_string()
    })
}

fn session_evidence_failure_token(error: &executors::SessionEvidenceError) -> &'static str {
    use executors::SessionEvidenceError as Error;
    match error {
        Error::MissingTerminalObject => "session-evidence-missing-terminal",
        Error::DuplicateTerminalObject => "session-evidence-duplicate-terminal",
        Error::MalformedJson => "session-evidence-malformed-json",
        Error::MissingField(_) => "session-evidence-missing-field",
        Error::InvalidField(_) => "session-evidence-invalid-field",
        Error::MismatchedSession => "session-evidence-mismatched-session",
        Error::Truncated => "session-evidence-truncated",
        Error::Oversized => "session-evidence-oversized",
    }
}

fn apply_session_evidence_failure(
    result: &mut crate::dispatch::DispatchResult,
    reason: &mut Option<String>,
    token: &str,
) {
    if !matches!(
        result.terminal_state,
        TerminalState::Timeout | TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
    ) {
        result.terminal_state = TerminalState::DisconnectedPartial;
    }
    append_post_reason(reason, token);
    if !result.stderr.is_empty() {
        result.stderr.push('\n');
    }
    result.stderr.push_str(token);
}

/// `true` when `effort` is a non-empty argv-safe token: every char is in
/// `[A-Za-z0-9._-]`. This is the syntactic contract enforced before an `effort`
/// value is embedded in any native flag (notably the Codex `-c` TOML override),
/// so a value can never carry a quote/whitespace/control char that would break it.
fn is_valid_effort(effort: &str) -> bool {
    !effort.is_empty()
        && effort
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn resolve_launch_availability(executor: &str) -> crate::availability::Availability {
    let path = std::env::var("PATH").ok();
    #[cfg(windows)]
    let path_ext = std::env::var("PATHEXT").ok();
    #[cfg(not(windows))]
    let path_ext: Option<String> = None;
    let explicit = if Path::new(executor).components().count() > 1 {
        vec![PathBuf::from(executor)]
    } else {
        Vec::new()
    };
    crate::availability::resolve(&crate::availability::SearchSpec {
        operation: "resolve dispatch launch path",
        name: executor,
        explicit_paths: &explicit,
        path: path.as_deref(),
        path_ext: path_ext.as_deref(),
        windows: cfg!(windows),
    })
}

/// The Copilot CLI's host MCP config path: `~/.copilot/mcp-config.json`. `None`
/// when the home directory cannot be resolved.
fn copilot_mcp_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".copilot").join("mcp-config.json"))
}

/// Resolve the Copilot MCP server names to disable, from the Copilot CLI's own host
/// config (the set Copilot actually loads). Returns `(names, warning)`:
/// - path `None` or file missing → `(empty, None)` — a valid, expected state.
/// - file present but unreadable or not valid JSON → `(empty, Some(warning))` —
///   never silent.
/// - valid JSON → sorted top-level `mcpServers` keys (empty if the key is absent).
///
/// No owner-local server name is ever hardcoded; the list is entirely host-derived.
/// Names are sorted so the resulting argv is deterministic.
fn copilot_mcp_disable_names(path: Option<PathBuf>) -> (Vec<String>, Option<String>) {
    let Some(path) = path else {
        return (Vec::new(), None);
    };
    if !path.exists() {
        return (Vec::new(), None);
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            return (
                Vec::new(),
                Some(format!(
                    "copilot mcp config at {} is unreadable ({e}); no MCP servers disabled",
                    path.display()
                )),
            );
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            return (
                Vec::new(),
                Some(format!(
                    "copilot mcp config at {} is not valid JSON ({e}); no MCP servers disabled",
                    path.display()
                )),
            );
        }
    };
    let mut names: Vec<String> = value
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    (names, None)
}

/// Compose the local `SpawnConfig` for `entry` — the route-to-spawn seam. Pure: builds
/// executor args via the adapter and the log dir path, but performs no I/O and no spawn.
/// `mcp_disable` is the caller-resolved list of MCP server names to disable (host-derived
/// for copilot, empty for every other executor). `entry.timeout_secs`, when set, overrides
/// `args.timeout_secs` (the incoming CLI/dispatch-script default); absent, the incoming
/// value passes through unchanged. A route with `is_remote()` true takes a separate
/// remote-composition path.
pub fn build_local_spawn_config(
    entry: &RouteEntry,
    args: &DispatchArgs,
    spec: &str,
    mcp_disable: &[String],
) -> SpawnConfig {
    let executor_name = &entry.executor;
    let model = &entry.model;

    let (executor_args, stdin_spec) = match executors::get_adapter(executor_name) {
        Some(adapter) => {
            let input = executors::AdapterInvocationInput {
                model,
                workdir: &args.workdir,
                spec,
                effort: entry.effort.as_deref(),
                mcp_disable_servers: mcp_disable,
                timeout_secs: Some(entry.timeout_secs.unwrap_or(args.timeout_secs)),
            };
            let inv = if executor_name == "agy" {
                adapter.build_v2_invocation(&input, None)
            } else {
                adapter.build_invocation(&input)
            };
            let stdin = match inv.delivery {
                SpecDelivery::Stdin => spec.to_string(),
                SpecDelivery::CliFlag(_) => String::new(),
            };
            (inv.args, stdin)
        }
        None => (vec![], spec.to_string()),
    };

    SpawnConfig {
        executor: executor_name.clone(),
        executor_args,
        spec: stdin_spec,
        workdir: args.workdir.clone(),
        timeout_secs: entry.timeout_secs.unwrap_or(args.timeout_secs),
        task_id: args.task.clone(),
        phase: args.phase.as_str().to_string(),
        actual_model: model.clone(),
        log_dir: args
            .log_dir_override
            .clone()
            .unwrap_or_else(|| SpawnConfig::default_log_dir(&args.workdir)),
        receipt_path: args.receipt_path.clone(),
        contract_provenance: args.contract_provenance.clone(),
    }
}

/// Read the control-node's current git HEAD (full SHA) in `workdir`. `None` on any failure
/// (not a git repo, `git` unavailable, etc.) — the caller treats that as guard-unusable.
fn local_git_head(workdir: &std::path::Path) -> Option<String> {
    std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(workdir)
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                let head = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if head.is_empty() {
                    None
                } else {
                    Some(head)
                }
            } else {
                None
            }
        })
}

#[cfg(test)]
fn sync_log_postprocessing(log_path: &std::path::Path, result: &crate::dispatch::DispatchResult) {
    sync_log_postprocessing_with_session(log_path, result, result.session_id.as_deref());
}

fn sync_log_postprocessing_with_session(
    log_path: &std::path::Path,
    result: &crate::dispatch::DispatchResult,
    session_id: Option<&str>,
) {
    let Ok(content) = std::fs::read_to_string(log_path) else {
        return;
    };
    let mut changed = false;
    let mut updated = String::with_capacity(content.len());
    for line in content.lines() {
        if line.starts_with("terminal_state:") {
            updated.push_str(&format!("terminal_state:  {}", result.terminal_state));
            changed = true;
        } else if line.starts_with("session_id:") {
            updated.push_str(&format!(
                "session_id:      {}",
                session_id.unwrap_or("none")
            ));
            changed = true;
        } else if line == "---STDERR---" {
            updated.push_str(line);
            updated.push('\n');
            updated.push_str(&result.stderr);
            if !result.stderr.ends_with('\n') {
                updated.push('\n');
            }
            changed = true;
            break;
        } else {
            updated.push_str(line);
        }
        updated.push('\n');
    }
    if changed {
        let _ = std::fs::write(log_path, updated);
    }
}
/// Compose the remote `SpawnConfig` for a route with `sshTarget` + `remoteWorkdir` set.
/// Pure: assumes the caller already rejected `SpecDelivery::CliFlag` and confirmed
/// `entry.is_remote()`. The composed process is literally `ssh`; the actual agent CLI runs
/// on the far end of the held session via `remote_command`/`ssh_args` (see below).
/// `entry.timeout_secs`, when set, overrides `args.timeout_secs` the same way the local
/// path does.
pub fn build_remote_spawn_config(
    entry: &RouteEntry,
    args: &DispatchArgs,
    spec: &str,
) -> SpawnConfig {
    let lease = args
        .receipt_path
        .as_deref()
        .and_then(|path| derive_receipt_rel_path(path, &args.workdir))
        .map(RemoteReceiptLease::new);
    build_remote_spawn_config_with_lease(entry, args, spec, lease.as_ref())
}

fn build_remote_spawn_config_with_lease(
    entry: &RouteEntry,
    args: &DispatchArgs,
    spec: &str,
    receipt_lease: Option<&RemoteReceiptLease>,
) -> SpawnConfig {
    let executor_name = &entry.executor;
    let model = &entry.model;
    let remote_workdir = entry.remote_workdir.as_deref().unwrap_or_default();
    let target = entry.ssh_target.as_deref().unwrap_or_default();

    let executor_args = match executors::get_adapter(executor_name) {
        Some(adapter) => {
            let input = executors::AdapterInvocationInput {
                model,
                workdir: Path::new(remote_workdir),
                spec,
                effort: entry.effort.as_deref(),
                mcp_disable_servers: &[],
                timeout_secs: Some(entry.timeout_secs.unwrap_or(args.timeout_secs)),
            };
            if executor_name == "agy" {
                adapter.build_v2_invocation(&input, None).args
            } else {
                adapter.build_invocation(&input).args
            }
        }
        None => vec![],
    };

    let remote_cmd = remote_command_with_receipt_lease(
        remote_workdir,
        executor_name,
        &executor_args,
        receipt_lease,
    );
    let ssh_argv = ssh_args(target, &remote_cmd);

    SpawnConfig {
        executor: "ssh".to_string(),
        executor_args: ssh_argv,
        spec: spec.to_string(),
        workdir: args.workdir.clone(),
        timeout_secs: entry.timeout_secs.unwrap_or(args.timeout_secs),
        task_id: args.task.clone(),
        phase: args.phase.as_str().to_string(),
        actual_model: model.clone(),
        log_dir: args
            .log_dir_override
            .clone()
            .unwrap_or_else(|| SpawnConfig::default_log_dir(&args.workdir)),
        // Receipt verification for remote dispatch happens via an explicit post-run
        // fetch-over-ssh step in `run_dispatch` (the receipt lives on the *remote*
        // filesystem, not locally) — never the local-file check `spawn_executor` runs
        // when `receipt_path` is set. See the remote branch's fetch step.
        receipt_path: None,
        contract_provenance: args.contract_provenance.clone(),
    }
}

/// POSIX single-quote escape: `'` → `'\''`. Wraps `s` in single quotes so it is
/// safe to interpolate into a remote shell command regardless of content.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'\''"#))
}

/// Compose the remote command: `cd '<workdir>' && '<executor>' '<arg>' …`.
pub fn remote_command(workdir: &str, executor: &str, args: &[String]) -> String {
    let mut cmd = format!("cd {} && {}", shell_quote(workdir), shell_quote(executor));
    for a in args {
        cmd.push(' ');
        cmd.push_str(&shell_quote(a));
    }
    cmd
}

/// Shell prefix that exports the remote TESTER `CARGO_TARGET_DIR` as slot 0 of the plan under
/// the remote workdir. It is absent when the plan scope is refused.
fn remote_target_dir_prefix(remote_workdir: &str, prompt: &Path) -> Option<String> {
    let scope = crate::dispatch::plan_scope_from_prompt(prompt).ok()?;
    Some(format!(
        "CARGO_TARGET_DIR={}; export CARGO_TARGET_DIR; ",
        shell_quote(&format!(
            "{}/{}",
            remote_workdir.trim_end_matches('/'),
            crate::dispatch::plan_slot_relative_dir(&scope, 0)
        ))
    ))
}

/// Compose the remote executor command with a same-shell receipt freshness
/// precondition. Keeping invalidation and spawn in one remote shell prevents a
/// second SSH round trip from reopening a stale-receipt window.
pub fn remote_command_with_receipt_freshness(
    workdir: &str,
    executor: &str,
    args: &[String],
    receipt_rel: Option<&str>,
) -> String {
    let lease = receipt_rel.map(RemoteReceiptLease::new);
    remote_command_with_receipt_lease(workdir, executor, args, lease.as_ref())
}

#[derive(Debug)]
struct RemoteReceiptLease {
    rel: String,
    lock_rel: String,
    owner_token: String,
}

impl RemoteReceiptLease {
    fn new(rel: impl Into<String>) -> Self {
        let rel = rel.into();
        let lock_rel = format!(
            "{}/{:016x}.lockdir",
            LEASE_ROOT,
            remote_receipt_lock_hash(&rel)
        );
        let sequence = REMOTE_RECEIPT_LEASE_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let owner_token = format!("{:x}-{nanos:x}-{sequence:x}", std::process::id());
        Self {
            rel,
            lock_rel,
            owner_token,
        }
    }

    fn owner_rel(&self) -> String {
        format!("{}/owner", self.lock_rel)
    }

    fn cleanup_command(&self, workdir: &str) -> String {
        let owner_rel = self.owner_rel();
        format!(
            "cd {wd} && test \"$(cat {owner} 2>/dev/null)\" = {token} && rm -f -- {owner} && rmdir -- {lock}",
            wd = shell_quote(workdir),
            owner = shell_quote(&owner_rel),
            token = shell_quote(&self.owner_token),
            lock = shell_quote(&self.lock_rel),
        )
    }
}

fn remote_command_with_receipt_lease(
    workdir: &str,
    executor: &str,
    args: &[String],
    lease: Option<&RemoteReceiptLease>,
) -> String {
    let executor_cmd = remote_command(workdir, executor, args);
    let Some(lease) = lease else {
        return executor_cmd;
    };
    let fail_evidence = format!("{REMOTE_RECEIPT_FRESHNESS_MARKER} lock={}", lease.lock_rel);
    let fail = format!(
        "printf '%s\\n' {} >&2; exit {REMOTE_RECEIPT_FRESHNESS_EXIT}",
        shell_quote(&fail_evidence)
    );
    let Some(parts) = safe_remote_relative_components(&lease.rel) else {
        return fail;
    };
    if parts.starts_with(&[".dev", "pipeline", ".locks"]) {
        return fail;
    }

    let quoted_rel = shell_quote(&lease.rel);
    let mut receipt_checks = remote_link_checks(&parts);
    let managed_receipt = parts.starts_with(&[".dev", "pipeline"])
        && parts.len() > 2
        && parts
            .last()
            .is_some_and(|part| part.ends_with(".receipt.md"));
    if managed_receipt {
        receipt_checks.push(format!("rm -f -- {quoted_rel}"));
    } else {
        receipt_checks.push(format!("test ! -e {quoted_rel}"));
    }
    let freshness = receipt_checks.join(" && ");

    let lock_root = LEASE_ROOT;
    let lock_parts = [".dev", "pipeline", ".locks"];
    let mut lease_checks = remote_link_checks(&lock_parts);
    lease_checks.insert(3, format!("mkdir -p -- {}", shell_quote(lock_root)));
    let lease_precondition = lease_checks.join(" && ");
    let owner_rel = lease.owner_rel();
    let abandon = format!(
        "rm -f -- {owner}; rmdir -- {lock}",
        owner = shell_quote(&owner_rel),
        lock = shell_quote(&lease.lock_rel),
    );
    let acquire = format!(
        "if mkdir -- {lock}; then printf '%s\\n' {token} > {owner} || {{ {abandon}; {fail}; }}; else {fail}; fi",
        lock = shell_quote(&lease.lock_rel),
        token = shell_quote(&lease.owner_token),
        owner = shell_quote(&owner_rel),
    );

    let executor_tail = executor_cmd
        .strip_prefix(&format!("cd {} && ", shell_quote(workdir)))
        .unwrap_or(&executor_cmd);
    format!(
        "cd {wd} && {{ {lease_precondition} || {{ {fail}; }}; }} && {acquire} && {{ {freshness} || {{ {abandon}; {fail}; }}; }} && {executor_tail}",
        wd = shell_quote(workdir),
    )
}

fn remote_link_checks(parts: &[&str]) -> Vec<String> {
    let mut checks = Vec::new();
    let mut prefix = String::new();
    for part in parts {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        checks.push(format!("test ! -L {}", shell_quote(&prefix)));
    }
    checks
}

fn remote_receipt_lock_hash(rel: &str) -> u64 {
    rel.as_bytes()
        .iter()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
}

fn safe_remote_relative_components(rel: &str) -> Option<Vec<&str>> {
    let parts: Vec<_> = rel.split('/').collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    Some(parts)
}

/// Compose the full `ssh` argv: `["-o", "BatchMode=yes", "<target>", "<remote_cmd>"]`.
pub fn ssh_args(target: &str, remote_cmd: &str) -> Vec<String> {
    vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        target.to_string(),
        remote_cmd.to_string(),
    ]
}

/// Join a remote workdir with a workdir-relative receipt path (forward-slash, POSIX remote only).
pub fn remote_receipt_path(remote_workdir: &str, rel: &str) -> String {
    format!("{}/{}", remote_workdir.trim_end_matches('/'), rel)
}

/// Compose the remote receipt-fetch command: print the receipt file's bytes to stdout.
pub fn receipt_fetch_command(remote_workdir: &str, rel: &str) -> String {
    let Some(parts) = safe_remote_relative_components(rel) else {
        return "false".to_string();
    };
    let mut checks = remote_link_checks(&parts);
    checks.push(format!("test -f {}", shell_quote(rel)));
    checks.push(format!("cat -- {}", shell_quote(rel)));
    format!(
        "cd {} && {}",
        shell_quote(remote_workdir),
        checks.join(" && ")
    )
}

/// Derive the workdir-relative receipt path from a resolved local receipt path.
/// `None` means `receipt_path` was not under `workdir` — i.e. the caller passed an
/// explicit absolute `--receipt`, which is unsupported on a remote route
/// (`remote-absolute-receipt-unsupported`; the control-node absolute path must never
/// be embedded into the remote spec).
pub fn derive_receipt_rel_path(
    receipt_path: &std::path::Path,
    workdir: &std::path::Path,
) -> Option<String> {
    let rel = match receipt_path.strip_prefix(workdir) {
        Ok(rel) => rel,
        Err(_) if receipt_path.is_absolute() || receipt_path.to_string_lossy().starts_with('/') => {
            return None;
        }
        Err(_) => receipt_path,
    };
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// Pre-run guard: remote HEAD must equal `expected_head` and the remote tree must be clean.
/// Prints `PARITY_OK` only when both hold; any mismatch or dirty tree leaves no `PARITY_OK` line.
pub fn guard_command(remote_workdir: &str, expected_head: &str) -> String {
    format!(
        "cd {wd} && test \"$(git rev-parse HEAD)\" = {head} && test -z \"$(git status --porcelain)\" && echo PARITY_OK",
        wd = shell_quote(remote_workdir),
        head = shell_quote(expected_head),
    )
}

/// Fetch remote mutations as a binary-safe patch: stage everything, diff cached, then unstage.
/// Leaves the remote tree byte-identical to before the fetch (staging is reset, nothing committed).
pub fn diff_fetch_command(remote_workdir: &str) -> String {
    format!(
        "cd {wd} && git add -A && git diff --cached --binary && git reset -q",
        wd = shell_quote(remote_workdir),
    )
}

/// Destructive remote cleanup: hard-reset + remove untracked files/dirs. Only ever run after a
/// successful local `git apply` of the fetched diff — see `crates/dispatch/src/run.rs` remote branch.
pub fn cleanup_command(remote_workdir: &str) -> String {
    format!(
        "cd {wd} && git reset --hard -q && git clean -fdq",
        wd = shell_quote(remote_workdir),
    )
}

#[cfg(test)]
mod route_to_spawn_baseline_tests {
    use super::*;
    use crate::cli::DispatchArgs;
    use crate::stage::Phase;
    use std::path::PathBuf;

    fn local_entry() -> RouteEntry {
        RouteEntry {
            executor: "claude".to_string(),
            model: "claude-sonnet-4-6".to_string(),
            ssh_target: None,
            remote_workdir: None,
            effort: None,
            timeout_secs: None,
        }
    }

    fn args() -> DispatchArgs {
        DispatchArgs {
            phase: Phase::Implement,
            task: "example-task".to_string(),
            workdir: PathBuf::from("/tmp/gal-workdir"),
            timeout_secs: 300,
            routing_path: None,
            receipt_path: None,
            ..DispatchArgs::default()
        }
    }

    #[test]
    fn finalize_review_accepts_one_shot_route_before_receipt_gate() {
        let request = crate::routing::OneShotRouteRequest {
            executor: Some("claude".into()),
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
        let mut dispatch_args = args();
        dispatch_args.phase = Phase::FinalizeReview;

        let outcome = run_dispatch_with_context(
            &dispatch_args,
            "review spec",
            Some(&crate::dispatch::AttemptContext::default().with_routed_binding(binding)),
        );

        assert_eq!(outcome.reason.as_deref(), Some("pipeline-receipt-required"));
        assert_eq!(outcome.exit_code, 2);
    }

    #[test]
    fn local_route_spawn_config_uses_configured_executor_not_ssh() {
        let entry = local_entry();
        let cfg = build_local_spawn_config(&entry, &args(), "spec text", &[]);
        assert_eq!(cfg.executor, "claude");
        assert_ne!(cfg.executor, "ssh");
    }

    #[test]
    fn local_route_spawn_config_preserves_task_phase_model_workdir() {
        let entry = local_entry();
        let a = args();
        let cfg = build_local_spawn_config(&entry, &a, "spec text", &[]);
        assert_eq!(cfg.task_id, "example-task");
        assert_eq!(cfg.phase, "implement");
        assert_eq!(cfg.actual_model, "claude-sonnet-4-6");
        assert_eq!(cfg.workdir, PathBuf::from("/tmp/gal-workdir"));
    }

    #[test]
    fn local_route_spawn_config_delivers_spec_on_stdin_for_stdin_adapters() {
        // claude's adapter uses stdin delivery — the spec must appear verbatim on stdin,
        // not folded into executor_args.
        let entry = local_entry();
        let cfg = build_local_spawn_config(&entry, &args(), "the task spec", &[]);
        assert_eq!(cfg.spec, "the task spec");
    }

    #[test]
    fn local_route_spawn_config_sets_default_log_dir_under_workdir() {
        let entry = local_entry();
        let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
        assert_eq!(
            cfg.log_dir,
            PathBuf::from("/tmp/gal-workdir")
                .join(".dev/pipeline")
                .join(gal_foundation::time::utc_date_compact())
                .join("test-direct")
        );
    }

    #[test]
    fn local_route_spawn_config_threads_receipt_path() {
        let entry = local_entry();
        let mut a = args();
        a.receipt_path = Some(PathBuf::from(
            "/tmp/gal-workdir/.dev/pipeline/plan-fixture/example.receipt.md",
        ));
        let cfg = build_local_spawn_config(&entry, &a, "spec", &[]);
        assert_eq!(
            cfg.receipt_path,
            Some(PathBuf::from(
                "/tmp/gal-workdir/.dev/pipeline/plan-fixture/example.receipt.md"
            ))
        );
    }

    #[test]
    fn codex_local_spawn_config_bypasses_codex_sandbox_for_each_phase() {
        for phase in ["implement", "test", "audit"] {
            let mut dispatch_args = args();
            dispatch_args.phase = crate::stage::Phase::from_str(phase).unwrap();
            let entry = RouteEntry {
                executor: "codex".to_string(),
                model: "gpt-5".to_string(),
                ssh_target: None,
                remote_workdir: None,
                effort: None,
                timeout_secs: None,
            };
            let config = build_local_spawn_config(&entry, &dispatch_args, "spec", &[]);
            assert!(config
                .executor_args
                .iter()
                .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox"));
            assert!(!config
                .executor_args
                .iter()
                .any(|arg| arg == "-s" || arg == "--sandbox" || arg == "workspace-write"));
        }
    }

    #[test]
    fn unset_log_dir_override_is_byte_identical_to_default() {
        let entry = local_entry();
        let a = args();
        assert!(a.log_dir_override.is_none());
        let cfg = build_local_spawn_config(&entry, &a, "spec", &[]);
        assert_eq!(
            cfg.log_dir,
            SpawnConfig::default_log_dir(&PathBuf::from("/tmp/gal-workdir")),
            "unset log_dir_override must produce the date-root default log_dir"
        );
    }

    #[test]
    fn log_dir_override_is_honored_in_composed_spawn_config() {
        let entry = local_entry();
        let mut a = args();
        a.log_dir_override = Some(PathBuf::from(
            "/tmp/gal-workdir/.dev/executor-smoke/run-1/logs",
        ));
        let cfg = build_local_spawn_config(&entry, &a, "spec", &[]);
        assert_eq!(
            cfg.log_dir,
            PathBuf::from("/tmp/gal-workdir/.dev/executor-smoke/run-1/logs")
        );
    }

    #[test]
    fn contract_provenance_reaches_local_and_remote_spawn_config_identically() {
        use crate::dispatch::ContractProvenance;

        let provenance = ContractProvenance {
            path: PathBuf::from(
                "/tmp/gal-workdir/plugins/gal-core/agents/golem-implementer.agent.md",
            ),
            source: "workdir".to_string(),
        };

        let mut a = args();
        a.contract_provenance = Some(provenance.clone());

        let local_entry = local_entry();
        let local_cfg = build_local_spawn_config(&local_entry, &a, "spec", &[]);
        assert_eq!(local_cfg.contract_provenance, Some(provenance.clone()));

        let remote_entry = RouteEntry {
            executor: "claude".to_string(),
            model: "claude-sonnet-4-6".to_string(),
            ssh_target: Some("user@build-box".to_string()),
            remote_workdir: Some("/home/user/gal-remote".to_string()),
            effort: None,
            timeout_secs: None,
        };
        let remote_cfg = build_remote_spawn_config(&remote_entry, &a, "spec");
        assert_eq!(remote_cfg.contract_provenance, Some(provenance));
    }

    #[test]
    fn local_spawn_config_preserves_incoming_timeout_when_route_has_none() {
        let entry = local_entry();
        assert_eq!(entry.timeout_secs, None);
        let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
        assert_eq!(cfg.timeout_secs, 300);
    }

    #[test]
    fn local_spawn_config_uses_route_timeout_override_when_set() {
        let mut entry = local_entry();
        entry.timeout_secs = Some(900);
        let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
        assert_eq!(cfg.timeout_secs, 900);
    }

    #[test]
    fn remote_spawn_config_uses_route_timeout_override_when_set() {
        let mut entry = RouteEntry {
            executor: "claude".to_string(),
            model: "claude-sonnet-4-6".to_string(),
            ssh_target: Some("user@build-box".to_string()),
            remote_workdir: Some("/home/user/gal-remote".to_string()),
            effort: None,
            timeout_secs: None,
        };
        let cfg = build_remote_spawn_config(&entry, &args(), "spec");
        assert_eq!(cfg.timeout_secs, 300);

        entry.timeout_secs = Some(120);
        let cfg = build_remote_spawn_config(&entry, &args(), "spec");
        assert_eq!(cfg.timeout_secs, 120);
    }
}

#[cfg(test)]
mod remote_dispatch_branch_tests {
    use super::*;
    use crate::cli::DispatchArgs;
    use crate::stage::Phase;
    use std::path::PathBuf;

    fn remote_entry(executor: &str) -> RouteEntry {
        RouteEntry {
            executor: executor.to_string(),
            model: "claude-sonnet-4-6".to_string(),
            ssh_target: Some("user@build-box".to_string()),
            remote_workdir: Some("/home/user/gal-remote".to_string()),
            effort: None,
            timeout_secs: None,
        }
    }

    fn args() -> DispatchArgs {
        DispatchArgs {
            phase: Phase::Implement,
            task: "example-task".to_string(),
            workdir: PathBuf::from("/tmp/gal-workdir"),
            timeout_secs: 300,
            routing_path: None,
            receipt_path: None,
            ..DispatchArgs::default()
        }
    }

    #[test]
    fn remote_spawn_config_uses_ssh_as_the_executor() {
        let entry = remote_entry("claude");
        let cfg = build_remote_spawn_config(&entry, &args(), "spec text");
        assert_eq!(cfg.executor, "ssh");
    }

    #[test]
    fn remote_spawn_config_composes_batch_mode_target_and_remote_command() {
        let entry = remote_entry("claude");
        let cfg = build_remote_spawn_config(&entry, &args(), "spec text");
        assert_eq!(cfg.executor_args[0], "-o");
        assert_eq!(cfg.executor_args[1], "BatchMode=yes");
        assert_eq!(cfg.executor_args[2], "user@build-box");
        let remote_cmd = &cfg.executor_args[3];
        assert!(remote_cmd.starts_with("cd '/home/user/gal-remote' && 'claude'"));
    }

    #[test]
    fn remote_spawn_config_places_receipt_freshness_before_executor() {
        let entry = remote_entry("claude");
        let mut dispatch_args = args();
        dispatch_args.receipt_path = Some(PathBuf::from(
            "/tmp/gal-workdir/.dev/pipeline/plan-fixture/plan/current-task-test.receipt.md",
        ));
        let cfg = build_remote_spawn_config(&entry, &dispatch_args, "spec text");
        let remote_cmd = &cfg.executor_args[3];
        let invalidation = remote_cmd.find("rm -f --").unwrap();
        let executor = remote_cmd.find("'claude'").unwrap();
        assert!(invalidation < executor);
        assert!(remote_cmd.contains(REMOTE_RECEIPT_FRESHNESS_MARKER));
        assert!(remote_cmd.contains("mkdir -- '.dev/pipeline/.locks/"));
    }

    #[test]
    fn remote_spawn_config_delivers_spec_on_stdin() {
        let entry = remote_entry("claude");
        let cfg = build_remote_spawn_config(&entry, &args(), "the task spec");
        assert_eq!(cfg.spec, "the task spec");
    }

    #[test]
    fn remote_spawn_config_preserves_task_phase_and_model() {
        let entry = remote_entry("codex");
        let cfg = build_remote_spawn_config(&entry, &args(), "spec");
        assert_eq!(cfg.task_id, "example-task");
        assert_eq!(cfg.phase, "implement");
        assert_eq!(cfg.actual_model, "claude-sonnet-4-6");
    }

    // Regression: an `agy` route's `--add-dir` must carry the *remote*
    // workdir (where agy actually runs, over ssh), not the local control-node
    // `args.workdir`. `remote_entry` sets `remote_workdir` to
    // "/home/user/gal-remote" while `args()` sets the local `workdir` to
    // "/tmp/gal-workdir" — the two differ, so this exercises the divergent
    // case. `ssh_args` always returns exactly four elements
    // (`-o`, `BatchMode=yes`, target, remote_cmd), and every adapter argument
    // — including `--add-dir` and its value — is POSIX-single-quoted inside
    // that fourth element by `remote_command`/`shell_quote`, so `--add-dir`
    // never appears as a standalone `executor_args` element.
    #[test]
    fn remote_spawn_config_uses_remote_workdir_for_agy_add_dir() {
        let entry = remote_entry("agy");
        let cfg = build_remote_spawn_config(&entry, &args(), "spec text");
        assert_eq!(cfg.executor_args.len(), 4);
        let remote_cmd = &cfg.executor_args[3];
        assert!(
            remote_cmd.contains("'--add-dir' '/home/user/gal-remote'"),
            "remote spawn config should use remote_workdir not args.workdir"
        );
        assert!(
            !remote_cmd.contains("/tmp/gal-workdir"),
            "remote spawn config should use remote_workdir not args.workdir"
        );
    }

    fn write_routing(dir: &std::path::Path, json: &str) -> PathBuf {
        let p = dir.join("routing.json");
        std::fs::write(&p, json).unwrap();
        p
    }

    fn effort_args(routing: PathBuf, workdir: PathBuf) -> DispatchArgs {
        DispatchArgs {
            phase: Phase::Audit, // role AUDITOR
            task: "example-task".to_string(),
            workdir,
            timeout_secs: 5,
            routing_path: Some(routing),
            stdout_quiet: true,
            ..DispatchArgs::default()
        }
    }

    #[test]
    fn copilot_mcp_disable_missing_file_is_empty_no_warning() {
        let tmp = tempfile::TempDir::new().unwrap();
        let missing = tmp.path().join("nope.json");
        let (names, warn) = copilot_mcp_disable_names(Some(missing));
        assert!(names.is_empty());
        assert!(
            warn.is_none(),
            "missing file is a valid empty state, no warning"
        );
        assert_eq!(copilot_mcp_disable_names(None).0.len(), 0);
    }

    #[test]
    fn copilot_mcp_disable_reads_sorted_keys_no_hardcoded_names() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("mcp-config.json");
        std::fs::write(
            &cfg,
            r#"{"mcpServers":{"zeta":{"command":"z"},"alpha":{"command":"a"}}}"#,
        )
        .unwrap();
        let (names, warn) = copilot_mcp_disable_names(Some(cfg));
        assert!(warn.is_none());
        assert_eq!(names, vec!["alpha".to_string(), "zeta".to_string()]);
    }

    #[test]
    fn copilot_mcp_disable_malformed_is_empty_with_warning() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("mcp-config.json");
        std::fs::write(&cfg, "{ not valid json ]]]").unwrap();
        let (names, warn) = copilot_mcp_disable_names(Some(cfg));
        assert!(names.is_empty());
        assert!(
            warn.is_some_and(|w| w.contains("not valid JSON")),
            "malformed config must warn, never silently fall back"
        );
    }

    #[test]
    fn copilot_mcp_disable_absent_key_is_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("mcp-config.json");
        std::fs::write(&cfg, r#"{"other":1}"#).unwrap();
        let (names, warn) = copilot_mcp_disable_names(Some(cfg));
        assert!(names.is_empty());
        assert!(warn.is_none());
    }

    #[test]
    fn effort_syntactic_contract() {
        assert!(is_valid_effort("high"));
        assert!(is_valid_effort("x-high"));
        assert!(is_valid_effort("gpt.5_mini-2"));
        assert!(!is_valid_effort("")); // empty
        assert!(!is_valid_effort("has space"));
        assert!(!is_valid_effort("quote\"d"));
        assert!(!is_valid_effort("new\nline"));
        assert!(!is_valid_effort("semi;colon"));
    }

    #[test]
    fn effort_on_unsupporting_executor_degrades_unsupported() {
        let tmp = tempfile::TempDir::new().unwrap();
        let routing = write_routing(
            tmp.path(),
            r#"{"executorRouting":{"executors":{"unregistered":"some-model"},"pipeline":{"AUDITOR":{"executor":"unregistered","effort":"high"}}}}"#,
        );
        let out = run_dispatch(&effort_args(routing, tmp.path().to_path_buf()), "spec");
        assert_eq!(out.reason.as_deref(), Some("unsupported-effort"));
        assert_eq!(out.exit_code, 2);
        assert!(out.log_path.is_none(), "must not spawn / write a log");
    }

    #[test]
    fn invalid_effort_on_supporting_executor_degrades_invalid() {
        let tmp = tempfile::TempDir::new().unwrap();
        let routing = write_routing(
            tmp.path(),
            r#"{"executorRouting":{"executors":{"claude":"claude-sonnet-4-6"},"pipeline":{"AUDITOR":{"executor":"claude","effort":"bad value"}}}}"#,
        );
        let out = run_dispatch(&effort_args(routing, tmp.path().to_path_buf()), "spec");
        assert_eq!(out.reason.as_deref(), Some("invalid-effort"));
        assert_eq!(out.exit_code, 2);
        assert!(out.log_path.is_none(), "must not spawn / write a log");
    }

    #[test]
    fn local_route_never_composes_ssh_argv() {
        let entry = RouteEntry {
            executor: "claude".to_string(),
            model: "claude-sonnet-4-6".to_string(),
            ssh_target: None,
            remote_workdir: None,
            effort: None,
            timeout_secs: None,
        };
        let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
        assert_ne!(cfg.executor, "ssh");
    }
}

#[cfg(test)]
mod remote_command_tests {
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
            remote_target_dir_prefix("/srv/repo/", Path::new(".dev/plans/feat-one.prompt.md"))
                .unwrap();
        assert_eq!(
            prefix,
            "CARGO_TARGET_DIR='/srv/repo/.dev/pipeline/feat-one/cargo-target-base'; \
             export CARGO_TARGET_DIR; "
        );
        assert!(!prefix.contains(".cargo-target"));
    }

    #[test]
    fn remote_shared_target_scope_matches_the_local_scope_for_odd_slugs_and_md_sources() {
        let odd =
            remote_target_dir_prefix("/srv/repo", Path::new(".dev/plans/feat one!.md")).unwrap();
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
        let receipt =
            PathBuf::from("/tmp/gal-workdir/.dev/pipeline/plan-fixture/example.receipt.md");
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
}

#[cfg(test)]
mod outcome_reason_tests {
    //! `DispatchOutcome.reason` carries the same machine-readable token the `Dispatch:`
    //! marker prints, so an in-process caller (the SSH executor-smoke adapter) can classify
    //! a degrade without parsing stdout. These exercise deterministic, network-free degrade
    //! paths; the remote receipt-fetch-failure reason (`remote-receipt-fetch-failed`) is
    //! exercised by the live remote path, not a unit test.
    use super::*;
    use crate::cli::DispatchArgs;
    use crate::stage::Phase;
    use std::io::Write;

    fn args_with_routing(routing_path: std::path::PathBuf) -> DispatchArgs {
        DispatchArgs {
            phase: Phase::Audit,
            task: "T-SMOKE".to_string(),
            workdir: std::env::temp_dir(),
            timeout_secs: 5,
            routing_path: Some(routing_path),
            stdout_quiet: true,
            ..DispatchArgs::default()
        }
    }

    #[test]
    fn no_routing_entry_reason_is_no_routing() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(b"{ \"executorRouting\": {} }").unwrap();
        let outcome = run_dispatch(&args_with_routing(f.path().to_path_buf()), "spec");
        assert_eq!(outcome.exit_code, 2);
        assert!(outcome.terminal_state.is_none());
        assert_eq!(outcome.reason.as_deref(), Some("no-routing"));
    }

    #[test]
    fn run_outcome_contract_carries_evidence_on_degraded_paths() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(b"{ \"executorRouting\": {} }").unwrap();
        let outcome = run_dispatch(&args_with_routing(f.path().to_path_buf()), "spec");
        assert!(matches!(
            outcome.evidence.availability,
            crate::availability::Availability::Unknown { .. }
        ));
        assert_eq!(outcome.evidence.receipt_snapshot, None);
        assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);
        assert_eq!(outcome.evidence.provider_started, Some(false));

        let mut unavailable = tempfile::NamedTempFile::new().unwrap();
        unavailable
            .write_all(
                br#"{ "executorRouting": { "executors": { "fixture-missing-executor": "model" }, "pipeline": { "AUDITOR": { "executor": "fixture-missing-executor" } } } }"#,
            )
            .unwrap();
        let outcome = run_dispatch(&args_with_routing(unavailable.path().to_path_buf()), "spec");
        assert!(matches!(
            outcome.evidence.availability,
            crate::availability::Availability::Missing { .. }
        ));
        assert_eq!(outcome.evidence.provider_started, Some(false));
        assert_eq!(outcome.evidence.receipt_snapshot, None);
        assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);

        let mut malformed_route = tempfile::NamedTempFile::new().unwrap();
        malformed_route.write_all(
            br#"{ "executorRouting": { "executors": { "claude": "model" }, "pipeline": { "AUDITOR": { "executor": "claude", "effort": "bad value" } } } }"#,
        ).unwrap();
        let outcome = run_dispatch(
            &args_with_routing(malformed_route.path().to_path_buf()),
            "spec",
        );
        assert_eq!(outcome.reason.as_deref(), Some("invalid-effort"));
        assert_eq!(outcome.evidence.provider_started, Some(false));
        assert!(matches!(
            outcome.evidence.availability,
            crate::availability::Availability::Unknown { .. }
        ));
        assert_eq!(outcome.evidence.receipt_snapshot, None);
        assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);

        let mut half_remote = tempfile::NamedTempFile::new().unwrap();
        half_remote.write_all(
            br#"{ "executorRouting": { "executors": { "claude": "model" }, "pipeline": { "AUDITOR": { "executor": "claude", "sshTarget": "user@remote" } } } }"#,
        ).unwrap();
        let outcome = run_dispatch(&args_with_routing(half_remote.path().to_path_buf()), "spec");
        assert_eq!(outcome.reason.as_deref(), Some("remote-missing-workdir"));
        assert_eq!(outcome.evidence.provider_started, Some(false));
        assert_eq!(outcome.evidence.receipt_snapshot, None);
        assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);
    }

    #[test]
    fn invalid_effort_with_provenance_still_degrades_cleanly() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(
            br#"{ "executorRouting": {
                "executors": { "claude": "claude-sonnet-4-6" },
                "pipeline": { "AUDITOR": { "executor": "claude", "effort": "not valid!" } }
            } }"#,
        )
        .unwrap();
        let mut args = args_with_routing(f.path().to_path_buf());
        args.contract_provenance = Some(crate::dispatch::ContractProvenance {
            path: std::path::PathBuf::from("/repo/plan.prompt.md"),
            source: "workdir".to_string(),
        });
        args.receipt_path = Some(std::path::PathBuf::from("receipt.md"));
        let outcome = run_dispatch(&args, "spec");
        assert_eq!(outcome.exit_code, 2);
        assert_eq!(outcome.reason.as_deref(), Some("invalid-effort"));
    }

    #[test]
    fn half_configured_remote_route_reason_is_remote_missing_workdir() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(
            br#"{ "executorRouting": {
                "executors": { "claude": "claude-sonnet-4-6" },
                "pipeline": { "AUDITOR": { "executor": "claude", "sshTarget": "user@remote" } }
            } }"#,
        )
        .unwrap();
        let outcome = run_dispatch(&args_with_routing(f.path().to_path_buf()), "spec");
        assert_eq!(outcome.exit_code, 2);
        assert_eq!(outcome.reason.as_deref(), Some("remote-missing-workdir"));
    }

    #[test]
    fn pipeline_dispatch_without_receipt_is_rejected() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(b"{ \"executorRouting\": {} }").unwrap();
        let mut args = args_with_routing(f.path().to_path_buf());
        args.contract_provenance = Some(crate::dispatch::ContractProvenance {
            path: std::path::PathBuf::from("/repo/plan.prompt.md"),
            source: "workdir".to_string(),
        });
        args.receipt_path = None;
        let outcome = run_dispatch(&args, "spec");
        assert_eq!(
            outcome.reason.as_deref(),
            Some("pipeline-receipt-required"),
            "pipeline dispatch without a receipt must be rejected"
        );
        assert_eq!(
            outcome.exit_code, 2,
            "pipeline dispatch without a receipt must be rejected"
        );
        assert_eq!(outcome.evidence.provider_started, Some(false));
        assert_eq!(outcome.evidence.receipt_snapshot, None);
        assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);
    }

    #[test]
    fn run_outcome_contract_mocked_ssh_receipt_output_obeys_exact_snapshot_cap() {
        let root = tempfile::tempdir().unwrap();
        let receipt_rel = PathBuf::from(".dev/pipeline/task.receipt.md");
        let output_file = root.path().join("mock-output");
        for (payload, overflows) in [(b"123".as_slice(), false), (b"1234".as_slice(), true)] {
            std::fs::write(&output_file, payload).unwrap();
            let mut prepared = prepare_receipt_path(root.path(), &receipt_rel).unwrap();
            #[cfg(unix)]
            let mut command = {
                let mut command = std::process::Command::new("cat");
                command.arg(&output_file);
                command
            };
            #[cfg(windows)]
            let mut command = {
                let mut command = std::process::Command::new("cmd");
                command.args(["/C", "type"]).arg(&output_file);
                command
            };
            // Keep the command disposable and deterministic while exercising the same
            // fetch, write_fetched, and snapshot path used by run_dispatch.
            command.env_clear();
            let fetched = fetch_and_snapshot_receipt(
                command,
                Duration::from_secs(2),
                3,
                &prepared,
                root.path().join(&receipt_rel),
            );
            if overflows {
                assert_eq!(
                    fetched.failure_reason,
                    Some("remote-receipt-fetch-too-large")
                );
                assert!(fetched.snapshot.is_none());
                assert!(!prepared.path().exists());
            } else {
                let snapshot = fetched.snapshot.expect("exact-limit receipt snapshot");
                assert_eq!(std::fs::read(prepared.path()).unwrap(), payload);
                assert_eq!(snapshot.bytes, payload);
                assert_eq!(
                    snapshot.sha256,
                    format!("{:x}", sha2::Sha256::digest(payload))
                );
                assert_eq!(snapshot.path, root.path().join(&receipt_rel));
            }
            prepared.release_checked().unwrap();
        }
    }
}

#[cfg(test)]
mod research_worker_role_marker_tests {
    //! Locked seam: the `role=` field rendering of the `Dispatch:` marker
    //! (and its degrade/stderr echoes) in `run_dispatch`. For a research dispatch
    //! (`DispatchArgs.worker` set to `Some(n)`), the marker's `role=` field must
    //! render `RESEARCHER#<n>`; a pipeline dispatch (`worker: None`) keeps the bare
    //! role name (e.g. `CODER`).
    //!
    //! `run_dispatch` prints the marker with `println!`/`eprintln!` directly.
    //! `DispatchOutcome` carries no field with the rendered role text, and this
    //! crate has no stdio-capture dev-dependency — adding one is out of this
    //! task's allowlist (`Cargo.toml` is not a Test Path, and Production Paths are
    //! frozen at the locked seam). To observe the actual printed bytes without
    //! touching either, this probe re-invokes the running test binary as a child
    //! process (`std::env::current_exe()`, always available to a `cargo test`
    //! binary — unlike `CARGO_BIN_EXE_*`, which Cargo sets only for integration
    //! tests/benches/examples, never for a lib's own unit-test binary) filtered to
    //! one marker-printing test with `--exact --nocapture`, and reads that child's
    //! real stdout.
    use super::*;
    use crate::cli::DispatchArgs;
    use crate::stage::Phase;
    use std::io::Write;
    use std::process::Command;

    /// Set only in the child process spawned by `run_role_marker_subprocess`, so
    /// the top-level `cargo test` run of this same test body is a no-op.
    const SUBPROCESS_ENV: &str = "GAL_ROLE_MARKER_SUBPROCESS";
    const WORKER_ENV: &str = "GAL_ROLE_MARKER_WORKER";
    const ROUTING_ENV: &str = "GAL_ROLE_MARKER_ROUTING_PATH";

    fn no_routing_args(
        phase: Phase,
        routing_path: std::path::PathBuf,
        worker: Option<u32>,
    ) -> DispatchArgs {
        DispatchArgs {
            phase,
            task: "STUB-03".to_string(),
            workdir: std::env::temp_dir(),
            timeout_secs: 5,
            routing_path: Some(routing_path),
            stdout_quiet: false,
            worker,
            ..DispatchArgs::default()
        }
    }

    /// The child-process body: runs `run_dispatch` against an empty routing table
    /// so it takes the deterministic, network-free `no-routing` degrade branch and
    /// prints the `Dispatch:` marker (with its `role=` field) to real stdout. Never
    /// asserts — the parent process reads this child's captured stdout instead.
    #[test]
    fn dispatch_marker_role_field_subprocess_body() {
        let Ok(_) = std::env::var(SUBPROCESS_ENV) else {
            return; // top-level `cargo test` run: not the filtered child, no-op.
        };
        let worker = std::env::var(WORKER_ENV).ok().and_then(|v| v.parse().ok());
        let routing_path = std::env::var(ROUTING_ENV).expect("parent sets routing path env");
        let phase = if worker.is_some() {
            Phase::Investigate
        } else {
            Phase::Implement
        };
        let args = no_routing_args(phase, std::path::PathBuf::from(routing_path), worker);
        let _ = run_dispatch(&args, "spec text");
    }

    /// Spawns this same test binary, filtered to `dispatch_marker_role_field_subprocess_body`
    /// with `worker` threaded through via env, and returns that child's real stdout.
    fn run_role_marker_subprocess(worker: Option<u32>) -> String {
        let mut routing = tempfile::NamedTempFile::new().expect("create temp routing file");
        routing
            .write_all(b"{ \"executorRouting\": {} }")
            .expect("write empty routing table");

        let exe = std::env::current_exe().expect("current test binary path");
        let mut cmd = Command::new(exe);
        cmd.arg("--exact")
            .arg("run::research_worker_role_marker_tests::dispatch_marker_role_field_subprocess_body")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(SUBPROCESS_ENV, "1")
            .env(ROUTING_ENV, routing.path());
        if let Some(w) = worker {
            cmd.env(WORKER_ENV, w.to_string());
        } else {
            cmd.env_remove(WORKER_ENV);
        }
        let output = cmd.output().expect("spawn self as child test process");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[test]
    fn research_dispatch_marker_renders_researcher_hash_worker() {
        let stdout = run_role_marker_subprocess(Some(2));
        assert!(
            stdout.contains("role=RESEARCHER#2"),
            "dispatch marker renders RESEARCHER#2"
        );
    }

    #[test]
    fn pipeline_dispatch_marker_keeps_bare_role_name() {
        let stdout = run_role_marker_subprocess(None);
        assert!(
            stdout.contains("role=CODER") && !stdout.contains("role=CODER#"),
            "pipeline dispatch marker keeps bare role name CODER"
        );
    }

    #[test]
    fn resolve_dispatch_mode_text_marker_reports_absent_host() {
        let stdout = run_role_marker_subprocess(None);
        assert!(stdout.contains("reason=no-routing host=none"), "{stdout}");
    }
}
