use super::*;

/// What `resume_host` does after a rejected host placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HostRejectionAction {
    /// Keep the current behavior.
    None,
    /// Write one format-resend record and keep the attempt open.
    WriteRecord,
    /// Persist `Blocked` with this reason in one coordinator write.
    Stop(String),
}

/// Decide the action after a rejected host placement from the captured kind,
/// the record count and the coordinator phase.
pub(super) fn host_rejection_action(
    kind: &HostCloseFailure,
    record_count: usize,
    phase: &str,
) -> HostRejectionAction {
    use pipeline::failure_triage::{triage, FailureDisposition, FailureKind, FailureTriageInput};
    use pipeline::phase_failure::PhaseFailure;
    match kind {
        HostCloseFailure::Kind(PhaseFailure::Format) => {
            let mut input = FailureTriageInput::of_kind(FailureKind::Format);
            input.format_resend_count = u32::try_from(record_count).unwrap_or(u32::MAX);
            match triage(&input) {
                FailureDisposition::FormatResendSameRole => HostRejectionAction::WriteRecord,
                _ => HostRejectionAction::Stop(format!("format-repair:{phase}")),
            }
        }
        HostCloseFailure::Kind(PhaseFailure::Executor) => {
            if executor_redispatch_allowed(record_count) {
                HostRejectionAction::WriteRecord
            } else {
                HostRejectionAction::Stop(format!("executor-failure:{phase}"))
            }
        }
        HostCloseFailure::Kind(PhaseFailure::RepairRoundsExhausted) => {
            HostRejectionAction::Stop(format!("format-repair-exhausted:{phase}"))
        }
        _ => HostRejectionAction::None,
    }
}
/// Act on a rejected host placement before `resume_host` returns its error.
/// The first two format rejections write one record each and leave the
/// coordinator bytes unchanged, so the attempt and its checkpoint stay open.
/// The third persists the stop in one coordinator write.
pub(super) fn host_rejection_follow_up(
    state: &mut CoordinatorState,
    path: &Path,
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    failure: &HostCloseFailure,
) -> Result<(), String> {
    let phase = state.phase.clone();
    let task = state.task_id.clone();
    let executor = matches!(
        failure,
        HostCloseFailure::Kind(pipeline::phase_failure::PhaseFailure::Executor)
    );
    let kind = if executor {
        EXECUTOR_REDISPATCH_KIND
    } else {
        FORMAT_RESEND_KIND
    };
    let dir = resend_archive_dir(path, &task, kind, &phase, state.retry.attempt);
    match host_rejection_action(failure, resend_record_count(&dir, false), &phase) {
        HostRejectionAction::None => Ok(()),
        HostRejectionAction::WriteRecord => {
            let attempt_id = state
                .active_attempt
                .as_ref()
                .map_or_else(|| manifest.attempt_id.clone(), |a| a.attempt_id.clone());
            let payload = manifest
                .receipt_path
                .as_ref()
                .and_then(|receipt| fs::read(receipt).ok());
            write_resend_record(
                &dir,
                &ResendRecord {
                    attempt_id: &attempt_id,
                    kind,
                    task: &task,
                    phase: &phase,
                    attempt_log: Some(manifest.log_path.to_string_lossy().replace('\\', "/")),
                    terminal_state: None,
                    fix_fingerprint: None,
                },
                payload.as_deref(),
            )
            .map(|_| ())
        }
        HostRejectionAction::Stop(reason) => {
            // Change only the next action of the persisted coordinator, so the
            // open attempt and its pending checkpoint stay as they are.
            let mut persisted: CoordinatorState =
                serde_json::from_value(read_bounded(path)?).map_err(|e| e.to_string())?;
            persisted.next_action = NextAction::Blocked { reason };
            atomic_write(
                path,
                &serde_json::to_vec_pretty(&persisted).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("format stop persistence failed: {e}"))?;
            state.next_action = persisted.next_action;
            Ok(())
        }
    }
}

/// Resend a host result that was placed and consumed but judged a format or an
/// executor failure: write one record, keep the placed block as the payload, remove it
/// from the prompt and re-enter the same phase. The orchestrator opens a new
/// host attempt. At the triage limit the phase stops as `format-repair`.
pub(super) fn host_consumed_format_follow_up(
    state: &mut CoordinatorState,
    path: &Path,
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    task: &str,
    phase: &str,
    failure: pipeline::failure_triage::FailureKind,
) -> Result<(), String> {
    use pipeline::failure_triage::{triage, FailureDisposition, FailureKind, FailureTriageInput};
    let executor = failure == FailureKind::ExecutorFailure;
    let (kind, stop) = if executor {
        (EXECUTOR_REDISPATCH_KIND, "executor-failure")
    } else {
        (FORMAT_RESEND_KIND, "format-repair")
    };
    let dir = resend_archive_dir(path, task, kind, phase, state.retry.attempt);
    let records = resend_record_count(&dir, false);
    let allowed = if executor {
        executor_redispatch_allowed(records)
    } else {
        let mut input = FailureTriageInput::of_kind(FailureKind::Format);
        input.format_resend_count = u32::try_from(records).unwrap_or(u32::MAX);
        triage(&input) == FailureDisposition::FormatResendSameRole
    };
    if !allowed {
        state.next_action = NextAction::Blocked {
            reason: format!("{stop}:{phase}"),
        };
        return Ok(());
    }
    let text = fs::read_to_string(&manifest.prompt)
        .map_err(|e| format!("{phase} prompt unavailable: {e}"))?;
    let section = if phase == "test" {
        "Test Results"
    } else {
        "Review Results"
    };
    let placed = task_result(&text, section, task);
    write_resend_record(
        &dir,
        &ResendRecord {
            attempt_id: &manifest.attempt_id,
            kind,
            task,
            phase,
            attempt_log: Some(manifest.log_path.to_string_lossy().replace('\\', "/")),
            terminal_state: Some("completed".into()),
            fix_fingerprint: None,
        },
        placed.as_deref().map(str::as_bytes),
    )?;
    if let Some(kept) = crate::commands::dispatch::remove_phase_result_section(&text, phase, task) {
        atomic_write(&manifest.prompt, kept.as_bytes())
            .map_err(|e| format!("{phase} result removal failed: {e}"))?;
    }
    state.next_action = NextAction::ResumeTask {
        task_id: task.to_owned(),
        phase: phase.to_owned(),
    };
    Ok(())
}

/// Kind of a failed host close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HostCloseFailure {
    Kind(pipeline::phase_failure::PhaseFailure),
    /// `WorkdirChanged` keeps the current boundary repair route.
    BoundaryRoute,
}

/// Map a host close error and the coordinator phase to a failure kind. The
/// host manifest names `implement` for both a plain implement and a fix, so
/// only the coordinator phase tells a fix apart.
pub(super) fn host_close_failure(
    error: &dispatch::run::HostAttemptCloseError,
    coordinator_phase: &str,
) -> HostCloseFailure {
    use dispatch::run::{HostAttemptCloseError as Close, HostAttemptPlacementOutcome};
    use pipeline::phase_failure::PhaseFailure;
    match error {
        Close::Placement(failure)
            if failure.outcome != HostAttemptPlacementOutcome::MayHaveWritten =>
        {
            HostCloseFailure::Kind(PhaseFailure::Format)
        }
        Close::NoWriteback if coordinator_phase == "fix" => {
            HostCloseFailure::Kind(PhaseFailure::Executor)
        }
        Close::WorkdirChanged => HostCloseFailure::BoundaryRoute,
        Close::Placement(_)
        | Close::NoWriteback
        | Close::Manifest
        | Close::Identity
        | Close::Claim
        | Close::Mutex
        | Close::Lease
        | Close::Log
        | Close::Session
        | Close::ModelEvidenceMissing
        | Close::ModelTierMismatch
        | Close::Prompt
        | Close::Receipt
        | Close::Publish
        | Close::PlacedNotPublished
        | Close::Cleanup => HostCloseFailure::Kind(PhaseFailure::Unclassified),
    }
}

/// Kind of a failed host resume close. A rejected placement takes the kind of
/// the placement step that rejected it, which `guarded_host_placement` captured.
pub(super) fn host_resume_failure(
    error: &dispatch::run::HostAttemptCloseError,
    coordinator_phase: &str,
    placement: Option<pipeline::phase_failure::PhaseFailure>,
) -> HostCloseFailure {
    match (host_close_failure(error, coordinator_phase), placement) {
        (HostCloseFailure::Kind(pipeline::phase_failure::PhaseFailure::Format), Some(step)) => {
            HostCloseFailure::Kind(step)
        }
        (failure, _) => failure,
    }
}

pub(super) fn guarded_host_placement<'a>(
    manifest: &'a dispatch::host_attempt_state::HostAttemptState,
    snapshot: &'a [u8],
    repair: &'a mut Option<crate::commands::format_repair::RepairInvocation>,
    kind: &'a std::cell::Cell<Option<pipeline::phase_failure::PhaseFailure>>,
) -> impl FnMut(&[u8]) -> Result<(), dispatch::run::HostAttemptPlacementFailure> + 'a {
    use crate::commands::dispatch::rejected_host_placement;
    use pipeline::phase_failure::PhaseFailure;
    move |bytes| {
        if !pipeline::task_spec::is_writeback_in_scope(&manifest.phase) {
            return Ok(());
        }
        let derived = match repair.as_mut() {
            Some(invocation) => match invocation.candidate(bytes) {
                Ok((derived, _)) => derived,
                Err(error) => {
                    kind.set(Some(match error {
                        pipeline::format_repair_text::RepairCandidateError::RoundsExhausted => {
                            PhaseFailure::RepairRoundsExhausted
                        }
                        pipeline::format_repair_text::RepairCandidateError::Format(_) => {
                            PhaseFailure::Format
                        }
                    }));
                    return Err(rejected_host_placement(error));
                }
            },
            None => bytes.to_vec(),
        };
        let derived =
            crate::commands::dispatch::validate_bounded_host_receipt(manifest, snapshot, &derived)
                .map_err(|error| {
                    kind.set(Some(error.phase_failure()));
                    rejected_host_placement(error)
                })?;
        observe_host_phase(manifest, bytes).map_err(|error| {
            kind.set(Some(error.kind.clone()));
            rejected_host_placement(error)
        })?;
        let rendered = crate::commands::converge_check::phase_writeback::testback_render_writeback(
            &manifest.worktree,
            &manifest.prompt,
            snapshot,
            &derived,
            &manifest.phase,
            &manifest.task,
            manifest.receipt_format,
        )
        .map_err(|error| {
            // A receipt format that predates the tables is no payload problem, so no repair starts.
            let stale = error
                .starts_with(crate::commands::converge_check::phase_writeback::AUDIT_FORMAT_STALE);
            kind.set(Some(if stale {
                PhaseFailure::Unclassified
            } else {
                PhaseFailure::Format
            }));
            rejected_host_placement(error)
        })?;
        atomic_write(&manifest.prompt, &rendered)
            .map_err(|error| crate::commands::dispatch::uncertain_host_placement(error.to_string()))
    }
}

pub(super) fn recover_host_cleanup(
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    manifest_path: &Path,
) -> Result<(), String> {
    // Cleanup is idempotent after exact terminal validation. Never remove another owner's lease.
    let owner = format!("owner_token={}", manifest.attempt_id);
    let locks = manifest.worktree.join(dispatch::dispatch::LEASE_ROOT);
    let receipt = manifest
        .receipt_path
        .as_ref()
        .ok_or("host receipt path missing")?;
    for entry in fs::read_dir(&locks).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            continue;
        }
        let body = fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
        if body.lines().nth(1) != Some(&owner) {
            continue;
        }
        let recorded = body
            .lines()
            .next()
            .and_then(|v| v.strip_prefix("receipt="))
            .ok_or("host receipt lease malformed")?;
        if !path_matches(recorded, &receipt.to_string_lossy()) {
            return Err("host receipt lease path mismatch".into());
        }
        fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
    }
    match dispatch::dispatch::PromptWriterLease::reattach(
        &manifest.worktree,
        &manifest.prompt,
        &manifest.attempt_id,
    ) {
        Ok(mut lease) => lease.release_confirmed().map_err(|e| e.to_string())?,
        Err(dispatch::dispatch::DispatchError::LeaseMissing) => {}
        Err(error) => return Err(error.to_string()),
    }
    match fs::remove_dir(manifest_path.with_extension("close-claim")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    for path in [&manifest.snapshot_path, &manifest.spec_path] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}
