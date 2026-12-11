use super::*;

/// Record kind of an executor redispatch.
pub(super) const EXECUTOR_REDISPATCH_KIND: &str = "executor-redispatch";

/// Terminal state of a backfill record when no terminal attempt log exists.
/// It is a record-only value and never redispatchable.
pub(super) const OWNER_DEAD_TERMINAL_STATE: &str = "owner-dead";

/// The repository root above `.dev/pipeline/<scope>/coordinator.json`.
pub(super) fn repository_of(coordinator: &Path) -> Option<&Path> {
    coordinator.ancestors().nth(4)
}

/// Record a fix executor failure. Within the budget, create the release marker
/// and return the in-process release of the redispatch. Past the budget, stop
/// as `executor-failure:fix`.
pub(super) fn redispatch_fix(
    state: &mut CoordinatorState,
    path: &Path,
    task: &str,
    attempt_id: &str,
    fingerprint: Option<String>,
    head_holds: bool,
) -> Result<Option<crate::commands::dispatch::FixReplayRelease>, String> {
    let dir = resend_archive_dir(
        path,
        task,
        EXECUTOR_REDISPATCH_KIND,
        "fix",
        state.retry.attempt,
    );
    if !executor_redispatch_allowed(resend_record_count(&dir, true)) {
        state.next_action = NextAction::Blocked {
            reason: "executor-failure:fix".into(),
        };
        return Ok(None);
    }
    let (attempt_log, terminal_state) =
        latest_attempt_log(&path.parent().unwrap_or(Path::new(".")).join(task));
    let record = write_resend_record(
        &dir,
        &ResendRecord {
            attempt_id,
            kind: EXECUTOR_REDISPATCH_KIND,
            task,
            phase: "fix",
            attempt_log,
            terminal_state,
            fix_fingerprint: fingerprint.clone(),
        },
        None,
    )?;
    // A redispatch without its create-new marker is not released.
    let marker = record
        .to_string_lossy()
        .replace(".record.json", ".released");
    let marker_created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
        .is_ok();
    Ok(Some(crate::commands::dispatch::FixReplayRelease {
        fingerprint: fingerprint.unwrap_or_default(),
        task: task.to_owned(),
        phase: "fix".into(),
        last_attempt_holds: head_holds,
        marker_created,
    }))
}

/// Whether `triage` allows one more executor redispatch after `records`.
pub(super) fn executor_redispatch_allowed(records: usize) -> bool {
    backfill_disposition(records)
        == pipeline::failure_triage::FailureDisposition::ExecutorRedispatchSameRole
}

/// The role that runs one phase, for the route stop detail.
pub(super) fn phase_role(phase: &str) -> &'static str {
    match phase {
        "test" => "TESTER",
        "audit" => "AUDITOR",
        _ => "CODER",
    }
}

/// Persist the immediate stop of an unresolvable route on `state`.
pub(super) fn stop_unresolvable_route(state: &mut CoordinatorState, phase: &str, reason: &str) {
    state.retry.last_failure = Some(format!("route-unresolvable:{}:{reason}", phase_role(phase)));
    state.next_action = NextAction::Blocked {
        reason: format!("executor-failure:{phase}"),
    };
}

/// Whether the record of `attempt_id` exists in the archive of either kind.
pub(super) fn attempt_has_record(
    coordinator: &Path,
    task: &str,
    phase: &str,
    retry_attempt: u32,
    attempt_id: &str,
) -> bool {
    [FORMAT_RESEND_KIND, EXECUTOR_REDISPATCH_KIND]
        .into_iter()
        .any(|kind| {
            resend_record_files(&resend_archive_dir(
                coordinator,
                task,
                kind,
                phase,
                retry_attempt,
            ))
            .iter()
            .filter_map(|path| fs::read(path).ok())
            .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .any(|value| value["attempt_id"] == attempt_id)
        })
}

/// Whether Entry backfills an attempt. The owner must be gone, no record of
/// either kind may name the attempt, the attempt must be routed, and a
/// terminal log that ends `completed` keeps the attach path.
pub(super) fn backfill_applies(
    ownership: AttemptOwnership,
    has_record: bool,
    host: bool,
    completed_log: bool,
) -> bool {
    ownership == AttemptOwnership::Dead && !has_record && !host && !completed_log
}

/// Whether a backfilled attempt may be redispatched. Only a proof that the
/// executor stopped allows it: a terminal attempt log, or on Windows the held
/// operation custody together with the kill-on-close Job Object.
pub(super) fn backfill_redispatch_allowed(
    has_terminal_log: bool,
    holds_custody: bool,
    windows: bool,
) -> bool {
    has_terminal_log || (holds_custody && windows)
}

/// Terminal state of a backfill record.
pub(super) fn backfill_terminal_state(log_terminal_state: Option<&str>) -> String {
    log_terminal_state
        .unwrap_or(OWNER_DEAD_TERMINAL_STATE)
        .to_owned()
}

/// Disposition of a backfill from the record count after the backfill.
pub(super) fn backfill_disposition(
    records_after: usize,
) -> pipeline::failure_triage::FailureDisposition {
    use pipeline::failure_triage::{triage, FailureKind, FailureTriageInput};
    let mut input = FailureTriageInput::of_kind(FailureKind::ExecutorFailure);
    // The backfill record counts, so a second record exhausts the budget.
    input.executor_redispatch_count = u32::try_from(records_after).unwrap_or(u32::MAX);
    triage(&input)
}

/// How Entry ended a backfill.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BackfillOutcome {
    /// The attempt was closed. The next Entry redispatches.
    Redispatch { record: PathBuf },
    /// The redispatch budget is exhausted and the stop is persisted.
    Stop,
}

/// Backfill one dead routed attempt: write an executor-redispatch record, then
/// close the attempt or stop by `triage`. Without a proof that the executor
/// stopped, only the record is written and the current refusal stays, with
/// `state` left open.
#[allow(clippy::too_many_arguments)]
pub(super) fn backfill_dead_attempt(
    coordinator_path: &Path,
    state: &mut CoordinatorState,
    attempt: &pipeline::coordinator::ActiveAttempt,
    terminal: Option<(&Path, &str)>,
    holds_custody: bool,
    windows: bool,
) -> Result<BackfillOutcome, String> {
    let log_state = terminal.and_then(|(_, log)| {
        log.lines()
            .find_map(|line| line.strip_prefix("terminal_state:"))
            .map(str::trim)
    });
    let dir = resend_archive_dir(
        coordinator_path,
        &state.task_id,
        EXECUTOR_REDISPATCH_KIND,
        &attempt.phase,
        state.retry.attempt,
    );
    let record = write_resend_record(
        &dir,
        &ResendRecord {
            attempt_id: &attempt.attempt_id,
            kind: EXECUTOR_REDISPATCH_KIND,
            task: &state.task_id.clone(),
            phase: &attempt.phase,
            attempt_log: terminal.map(|(path, _)| path.to_string_lossy().replace('\\', "/")),
            terminal_state: Some(backfill_terminal_state(log_state)),
            fix_fingerprint: None,
        },
        None,
    )?;
    if !backfill_redispatch_allowed(terminal.is_some(), holds_custody, windows) {
        return Err("attempt-owner-unknown: no terminal attempt log proves completion".into());
    }
    let evidence = match terminal {
        Some((path, log)) => format!("attempt-log:{}:{}", path.display(), digest(log.as_bytes())),
        None => format!("{EXECUTOR_REDISPATCH_KIND}:{OWNER_DEAD_TERMINAL_STATE}"),
    };
    state
        .finish_attempt(&attempt.attempt_id, Some(evidence))
        .map_err(|_| "attempt terminal transition failed".to_owned())?;
    let outcome = match backfill_disposition(resend_record_count(&dir, true)) {
        pipeline::failure_triage::FailureDisposition::ExecutorRedispatchSameRole => {
            BackfillOutcome::Redispatch { record }
        }
        _ => {
            state.next_action = NextAction::Blocked {
                reason: format!("executor-failure:{}", attempt.phase),
            };
            BackfillOutcome::Stop
        }
    };
    atomic_write(
        coordinator_path,
        &serde_json::to_vec_pretty(&*state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("attempt backfill persistence failed: {e}"))?;
    Ok(outcome)
}
