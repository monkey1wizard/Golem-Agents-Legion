use super::*;

/// Verdict of one guarded `test` or `audit` dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PhaseVerdict {
    Pass,
    Fail,
    SecurityOrProtectedPath,
    HostPending,
}

/// Branch of `Resume` that runs for a guarded phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResumePhaseHandler {
    Implement,
    Fix,
    TestOrAudit,
    Converge,
}

/// Map a guarded resume phase to the `Resume` branch that handles it. Returns
/// `None` for every phase `Resume` does not handle, so the caller can fail
/// closed before it writes the coordinator.
pub(super) fn resume_phase_handler(phase: &str) -> Option<ResumePhaseHandler> {
    match phase {
        "implement" => Some(ResumePhaseHandler::Implement),
        "fix" => Some(ResumePhaseHandler::Fix),
        "test" | "audit" => Some(ResumePhaseHandler::TestOrAudit),
        "converge" => Some(ResumePhaseHandler::Converge),
        _ => None,
    }
}

pub(super) fn guarded_phase_dispatch(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    skip_regressions: bool,
) -> Result<(ExitCode, PhaseVerdict), String> {
    // A format resend enters the same phase again in this driver call. The
    // triage limit ends the loop, because each resend leaves one record.
    loop {
        let (code, verdict, resend) = guarded_phase_attempt(
            state,
            path,
            prompt,
            task,
            phase,
            repair,
            one_shot_route.clone(),
            custody,
            skip_regressions,
        )?;
        if !resend {
            return Ok((code, verdict));
        }
    }
}

/// The newest attempt log of a task and its terminal state.
pub(super) fn latest_attempt_log(task_dir: &Path) -> (Option<String>, Option<String>) {
    let newest = fs::read_dir(task_dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|entry| {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            Some((modified, entry.path()))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path);
    let Some(log) = newest else {
        return (None, None);
    };
    let terminal_state = fs::read_to_string(&log).ok().and_then(|text| {
        text.lines().find_map(|line| {
            line.strip_prefix("terminal_state:")
                .map(|value| value.trim().to_owned())
        })
    });
    (
        Some(log.to_string_lossy().replace('\\', "/")),
        terminal_state,
    )
}

/// The receipt file of one routed `test` or `audit` dispatch.
pub(super) fn routed_phase_receipt_path(
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
) -> Result<PathBuf, String> {
    let repo_root = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("coordinator path has no repository root")?;
    Ok(
        repo_root.join(pipeline::support::receipt_path::resolve_receipt_path(
            Some(prompt),
            Some(task),
            format!("{task}-{phase}.receipt.md"),
        )?),
    )
}

/// Resend or stop a routed format failure, before the attempt close is
/// persisted. Returns `true` when the same phase is entered again.
#[allow(clippy::too_many_arguments)]
pub(super) fn routed_format_action(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    attempt_id: &str,
    judgment: &PhaseJudgment,
) -> Result<bool, String> {
    use pipeline::failure_triage::{triage, FailureDisposition, FailureKind, FailureTriageInput};
    if judgment.repair_rounds_exhausted {
        state.next_action = NextAction::Blocked {
            reason: format!("format-repair-exhausted:{phase}"),
        };
        return Ok(false);
    }
    if judgment.kind != Some(FailureKind::Format) {
        return Ok(false);
    }
    let dir = resend_archive_dir(path, task, FORMAT_RESEND_KIND, phase, state.retry.attempt);
    let mut input = FailureTriageInput::of_kind(FailureKind::Format);
    input.format_resend_count = u32::try_from(resend_record_count(&dir, true)).unwrap_or(u32::MAX);
    if triage(&input) != FailureDisposition::FormatResendSameRole {
        state.next_action = NextAction::Blocked {
            reason: format!("format-repair:{phase}"),
        };
        return Ok(false);
    }
    resend_routed_phase(
        state,
        path,
        prompt,
        task,
        phase,
        attempt_id,
        FORMAT_RESEND_KIND,
        &dir,
    )?;
    Ok(true)
}

/// Redispatch or stop a routed `test` or `audit` executor failure, before the
/// attempt close is persisted. Returns `true` when the same phase is entered
/// again. An unresolvable route stops at once.
#[allow(clippy::too_many_arguments)]
pub(super) fn routed_executor_action(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    attempt_id: &str,
    judgment: &PhaseJudgment,
    failure: Option<&pipeline::phase_failure::PhaseFailure>,
) -> Result<bool, String> {
    if judgment.kind != Some(pipeline::failure_triage::FailureKind::ExecutorFailure) {
        return Ok(false);
    }
    if let Some(pipeline::phase_failure::PhaseFailure::RouteUnresolvable(reason)) = failure {
        stop_unresolvable_route(state, phase, reason);
        return Ok(false);
    }
    let dir = resend_archive_dir(
        path,
        task,
        EXECUTOR_REDISPATCH_KIND,
        phase,
        state.retry.attempt,
    );
    if !executor_redispatch_allowed(resend_record_count(&dir, true)) {
        state.next_action = NextAction::Blocked {
            reason: format!("executor-failure:{phase}"),
        };
        return Ok(false);
    }
    resend_routed_phase(
        state,
        path,
        prompt,
        task,
        phase,
        attempt_id,
        EXECUTOR_REDISPATCH_KIND,
        &dir,
    )?;
    Ok(true)
}

/// Write one record, archive the rejected payload, remove the result section
/// from the prompt and resume the same phase.
#[allow(clippy::too_many_arguments)]
pub(super) fn resend_routed_phase(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    attempt_id: &str,
    kind: &str,
    dir: &Path,
) -> Result<(), String> {
    let receipt = routed_phase_receipt_path(path, prompt, task, phase)?;
    let payload = fs::read(&receipt).ok();
    let (attempt_log, terminal_state) =
        latest_attempt_log(&path.parent().unwrap_or(Path::new(".")).join(task));
    write_resend_record(
        dir,
        &ResendRecord {
            attempt_id,
            kind,
            task,
            phase,
            attempt_log,
            terminal_state,
            fix_fingerprint: None,
        },
        payload.as_deref(),
    )?;
    if payload.is_some() {
        // The archive now holds the rejected payload.
        fs::remove_file(&receipt).map_err(|e| format!("rejected receipt removal failed: {e}"))?;
    }
    let text =
        fs::read_to_string(prompt).map_err(|e| format!("{phase} prompt unavailable: {e}"))?;
    if let Some(kept) = crate::commands::dispatch::remove_phase_result_section(&text, phase, task) {
        atomic_write(prompt, kept.as_bytes())
            .map_err(|e| format!("{phase} result removal failed: {e}"))?;
    }
    state.next_action = NextAction::ResumeTask {
        task_id: task.to_owned(),
        phase: phase.to_owned(),
    };
    Ok(())
}

/// One guarded `test` or `audit` attempt. The third value is `true` when a
/// format failure is resent.
#[allow(clippy::too_many_arguments)]
pub(super) fn guarded_phase_attempt(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    skip_regressions: bool,
) -> Result<(ExitCode, PhaseVerdict, bool), String> {
    let coordinator_route_digest = one_shot_route
        .as_ref()
        .map(|binding| binding.digest().to_owned());
    let attempt_id = digest(
        format!(
            "{}:{}:{}:{}",
            task,
            phase,
            state.revision,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
        .as_bytes(),
    );
    state.phase = phase.to_string();
    state.task_id = task.to_string();
    state.retry.max_attempts = state.retry.max_attempts.max(3);
    if let Some(binding) = &one_shot_route {
        state
            .claim_attempt_routed(
                attempt_id.clone(),
                pipeline::coordinator::RouteBinding {
                    version: 1,
                    digest: binding
                        .digest()
                        .strip_prefix("sha256:")
                        .unwrap_or(binding.digest())
                        .to_owned(),
                },
            )
            .map_err(|e| e.to_string())?;
    } else {
        state
            .claim_attempt(attempt_id.clone())
            .map_err(|e| e.to_string())?;
    }
    atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        .map_err(|e| format!("{phase} claim persistence failed: {e}"))?;
    state
        .bind_process(
            std::process::id(),
            dispatch::dispatch::process_birth_identity(std::process::id()),
        )
        .map_err(|e| e.to_string())?;
    atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        .map_err(|e| format!("{phase} bind persistence failed: {e}"))?;
    let mut dispatch_args = vec![
        "pipeline".into(),
        prompt.to_string_lossy().into_owned(),
        "--phase".into(),
        phase.to_string(),
        "--task".into(),
        task.to_string(),
    ];
    if state.pinned_mode.as_deref() == Some("host-subagent") {
        dispatch_args.extend(["--dispatch".into(), "host-subagent".into()]);
    }
    let mut regression_driver = crate::commands::dispatch::RegressionDriver::new(
        state
            .active_attempt
            .clone()
            .ok_or("missing driver attempt")?,
        state.revision,
    );
    regression_driver.skip_regressions = skip_regressions;
    let dispatched = crate::commands::dispatch::cmd_pipeline_inner_with_binding(
        &dispatch_args,
        repair,
        one_shot_route,
        Some(custody),
        Some(&mut regression_driver),
    );
    // The typed kind of a failed dispatch.
    let dispatch_failure = regression_driver.phase_failure().cloned();
    let published: CoordinatorState =
        serde_json::from_value(read_bounded(path)?).map_err(|e| e.to_string())?;
    if published.has_pending_host_checkpoint() {
        *state = published;
        return Ok((dispatched, PhaseVerdict::HostPending, false));
    }
    let missing_host_checkpoint = state.pinned_mode.as_deref() == Some("host-subagent");
    let judgment = judge_phase_result(
        state,
        &PhaseResultInput {
            path,
            prompt,
            task,
            phase,
            dispatched,
            missing_host_checkpoint,
            route_digest: coordinator_route_digest.as_deref(),
            mode: AttemptCloseMode::Routed,
            attempt_id: &attempt_id,
            dispatch_failure: dispatch_failure.as_ref(),
        },
    )?;
    // The record is written before the attempt close is persisted. A host
    // open that published no checkpoint resends nothing, but an unresolvable
    // route still stops at once.
    let route_stop = matches!(
        dispatch_failure,
        Some(pipeline::phase_failure::PhaseFailure::RouteUnresolvable(_))
    );
    let resend = (!missing_host_checkpoint || route_stop)
        && (routed_format_action(state, path, prompt, task, phase, &attempt_id, &judgment)?
            || routed_executor_action(
                state,
                path,
                prompt,
                task,
                phase,
                &attempt_id,
                &judgment,
                dispatch_failure.as_ref(),
            )?);
    publish_guarded_close(state, path, regression_driver, phase)?;
    if missing_host_checkpoint {
        return Err("host dispatch did not publish a checkpoint".into());
    }
    Ok((dispatched, judgment.verdict, resend))
}

/// How the judged attempt is closed. A routed attempt is still active and the
/// judgment ends it with `finish_attempt`. A consumed host checkpoint already
/// ended the attempt, so the judgment only records its evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttemptCloseMode {
    Routed,
    HostConsumed,
}

/// Inputs of one `test` or `audit` result judgment.
pub(super) struct PhaseResultInput<'a> {
    pub(super) path: &'a Path,
    pub(super) prompt: &'a Path,
    pub(super) task: &'a str,
    pub(super) phase: &'a str,
    pub(super) dispatched: ExitCode,
    pub(super) missing_host_checkpoint: bool,
    pub(super) route_digest: Option<&'a str>,
    pub(super) mode: AttemptCloseMode,
    pub(super) attempt_id: &'a str,
    /// Kind of a failed routed dispatch. A host result passes `None`.
    pub(super) dispatch_failure: Option<&'a pipeline::phase_failure::PhaseFailure>,
}

/// Outcome of one judged `test` or `audit` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PhaseJudgment {
    pub(super) verdict: PhaseVerdict,
    /// Failure kind of a failed result. `None` for a pass, a dangerous result,
    /// a failed dispatch other than a format failure, and an unclassified result.
    pub(super) kind: Option<pipeline::failure_triage::FailureKind>,
    /// An audit safety flag is set. It is read before the kind.
    pub(super) safety_flag: bool,
    /// The dispatch used up the two-round format repair budget.
    repair_rounds_exhausted: bool,
}

/// Failure kind of a placed result by the fixed judgment order: `Verdict`
/// first, then `Pipeline Evidence`. A unique PASS with rejected evidence takes
/// the kind of the evidence rejection.
pub(super) fn result_failure_kind(
    result: &str,
    phase: &str,
    task: &str,
) -> Option<pipeline::failure_triage::FailureKind> {
    use pipeline::failure_triage::FailureKind;
    let verdict = if phase == "test" {
        test_verdict(result)
    } else {
        audit_verdict(result)
    };
    match verdict {
        Err(error) if error.is_format() => Some(FailureKind::Format),
        Err(_) => Some(FailureKind::Semantic),
        Ok(()) => match structured_security_gate(result, phase, task) {
            Ok(_) => Some(FailureKind::Semantic),
            Err(EvidenceRejection::Format) => Some(FailureKind::Format),
            Err(EvidenceRejection::Executor) => Some(FailureKind::ExecutorFailure),
            Err(EvidenceRejection::Unclassified) => None,
        },
    }
}

/// Judge one placed `test` or `audit` result and record the outcome on the
/// coordinator. Routed and host-subagent results share this judgment, so both
/// modes have the same pass condition and the same evidence strings.
#[cfg(test)]
pub(super) fn evaluate_phase_result(
    state: &mut CoordinatorState,
    input: &PhaseResultInput<'_>,
) -> Result<PhaseVerdict, String> {
    judge_phase_result(state, input).map(|judgment| judgment.verdict)
}

/// The shared judgment of `evaluate_phase_result`, with the failure kind.
pub(super) fn judge_phase_result(
    state: &mut CoordinatorState,
    input: &PhaseResultInput<'_>,
) -> Result<PhaseJudgment, String> {
    let PhaseResultInput {
        path,
        prompt,
        task,
        phase,
        dispatched,
        missing_host_checkpoint,
        route_digest,
        mode,
        attempt_id,
        dispatch_failure,
    } = *input;
    let result_section = if phase == "test" {
        "Test Results"
    } else {
        "Review Results"
    };
    let text = fs::read_to_string(prompt)
        .map_err(|e| format!("{phase} result prompt unavailable: {e}"))?;
    let result = task_result(&text, result_section, task).unwrap_or_default();
    // A rejected writeback leaves no result section in the prompt. The safety
    // flags of the rejected payload still precede the failure kind.
    let rejected = match dispatch_failure {
        Some(
            pipeline::phase_failure::PhaseFailure::Format
            | pipeline::phase_failure::PhaseFailure::RepairRoundsExhausted,
        ) => routed_phase_receipt_path(path, prompt, task, phase)
            .ok()
            .and_then(|receipt| fs::read_to_string(receipt).ok()),
        _ => None,
    };
    let safety_status =
        structured_security_gate(rejected.as_deref().unwrap_or(&result), phase, task);
    let repo_root = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("coordinator path has no repository root")?;
    let design_defect_reason = (phase == "audit")
        .then(|| repeated_repair_failure(&text, task, repo_root))
        .flatten();
    let safety_stop = phase == "audit"
        && safety_status.is_ok_and(|status| {
            status.security_failed
                || status.requires_out_of_allowlist_fix
                || status.high_or_critical_finding_open
        });
    let dangerous = safety_stop || design_defect_reason.is_some();
    // A reported pass without engine evidence is a self-reported result and stays NotRun.
    let claims_pass = result
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Verdict"))
        .any(|value| value.eq_ignore_ascii_case("PASS") || value.eq_ignore_ascii_case("NotRun"));
    let not_run = (phase == "test" && claims_pass)
        .then(|| {
            crate::commands::converge_check::consumer_task_evidence(repo_root, prompt, &text, task)
                .err()
        })
        .flatten();
    if let Some(reason) = &not_run {
        eprintln!(
            "gal pipeline: task {task}: {}",
            crate::commands::converge_check::consumer_not_run_summary(reason)
        );
    }
    let passed = !missing_host_checkpoint
        && dispatched == ExitCode::Success
        && if phase == "test" {
            not_run.is_none()
                && test_verdict(&result).is_ok()
                && safety_status.is_ok_and(|status| {
                    !status.security_failed
                        && !status.requires_out_of_allowlist_fix
                        && !status.high_or_critical_finding_open
                })
        } else {
            audit_verdict(&result).is_ok()
                && safety_status.is_ok_and(|status| {
                    !status.security_failed
                        && !status.requires_out_of_allowlist_fix
                        && !status.high_or_critical_finding_open
                })
        };
    let route_suffix = route_digest
        .map(|digest| format!(";route_digest={digest}"))
        .unwrap_or_default();
    let evidence = format!(
        "{phase}-dispatch:{dispatched:?};verdict:{}{route_suffix}",
        if passed {
            "pass"
        } else if dangerous {
            "security-or-protected-path"
        } else if not_run.is_some() {
            "not-run"
        } else {
            "fail"
        },
    );
    match mode {
        AttemptCloseMode::Routed => {
            state
                .finish_attempt(attempt_id, Some(evidence))
                .map_err(|e| e.to_string())?;
        }
        AttemptCloseMode::HostConsumed => {
            state.last_verified_evidence = Some(evidence);
        }
    }
    let verdict = if dangerous {
        PhaseVerdict::SecurityOrProtectedPath
    } else if passed {
        PhaseVerdict::Pass
    } else {
        PhaseVerdict::Fail
    };
    let kind = if passed || dangerous {
        None
    } else if let Some(failure) = dispatch_failure {
        // A failed dispatch carries its own kind.
        match failure {
            pipeline::phase_failure::PhaseFailure::Format => {
                Some(pipeline::failure_triage::FailureKind::Format)
            }
            pipeline::phase_failure::PhaseFailure::Executor
            | pipeline::phase_failure::PhaseFailure::RouteUnresolvable(_) => {
                Some(pipeline::failure_triage::FailureKind::ExecutorFailure)
            }
            _ => None,
        }
    } else if missing_host_checkpoint || dispatched != ExitCode::Success {
        None
    } else {
        result_failure_kind(&result, phase, task)
    };
    let repair_rounds_exhausted = !passed
        && !dangerous
        && matches!(
            dispatch_failure,
            Some(pipeline::phase_failure::PhaseFailure::RepairRoundsExhausted)
        );
    let format_failure = kind == Some(pipeline::failure_triage::FailureKind::Format);
    let executor_failure = kind == Some(pipeline::failure_triage::FailureKind::ExecutorFailure);
    if dangerous {
        if safety_stop {
            state.next_action = NextAction::Blocked {
                reason: "security-or-protected-path-finding".into(),
            };
        } else if let Some(reason) = design_defect_reason {
            let event = state
                .bind_design_stop(reason)
                .map_err(|error| error.to_string())?;
            state
                .record_design_stop(event)
                .map_err(|error| error.to_string())?;
        }
    } else if passed {
        state.last_verified_evidence = Some(format!("{phase}-verdict:pass{route_suffix}"));
    } else if !format_failure && !executor_failure && !repair_rounds_exhausted {
        // A format failure, an executor failure and an exhausted repair budget
        // consume no attempt. The caller resends, redispatches or stops.
        state.record_retry(format!("{phase}-verdict-failed"));
    }
    Ok(PhaseJudgment {
        verdict,
        kind,
        safety_flag: safety_stop,
        repair_rounds_exhausted,
    })
}

/// The phases one guarded `test` or `audit` resume dispatches in order.
pub(super) fn guarded_phase_list(phase: &str, audit_required: bool) -> Vec<&'static str> {
    match (phase, audit_required) {
        ("test", true) => vec!["test", "audit"],
        ("test", false) => vec!["test"],
        _ => vec!["audit"],
    }
}

/// The action that follows a passing `test` or `audit` judgment: a passing
/// TEST moves on to AUDIT when the task needs it and to convergence otherwise,
/// and a passing AUDIT moves on to convergence.
pub(super) fn next_action_after_pass(
    task: &str,
    phase: &str,
    audit_required: bool,
) -> Option<NextAction> {
    match phase {
        "test" if audit_required => Some(NextAction::ResumeTask {
            task_id: task.to_string(),
            phase: "audit".into(),
        }),
        "test" | "audit" => Some(NextAction::StartTask {
            task_id: task.to_string(),
            phase: "converge".into(),
        }),
        _ => None,
    }
}

/// Apply the routed follow-up of a judged host result to the coordinator: a
/// pass advances past the judged phase, and a scheduled retry goes to fix
/// mode, the same as the routed segment loop.
pub(super) fn host_judgment_follow_up(
    state: &mut CoordinatorState,
    task: &str,
    phase: &str,
    verdict: PhaseVerdict,
    audit_required: bool,
) {
    match verdict {
        PhaseVerdict::Pass => {
            if let Some(action) = next_action_after_pass(task, phase, audit_required) {
                if matches!(&action, NextAction::StartTask { phase, .. } if phase == "converge") {
                    state.phase = "converge".into();
                }
                state.next_action = action;
            }
        }
        _ => {
            if let NextAction::RetryTask {
                task_id, attempt, ..
            } = state.next_action.clone()
            {
                state.next_action = NextAction::RetryTask {
                    task_id,
                    phase: "fix".into(),
                    attempt,
                };
            }
        }
    }
}

/// Consume a host checkpoint and judge its result as one step. The consume
/// step ends the host attempt, the judge step records the outcome, and the
/// persistence callback runs exactly once with both applied, so a consumed
/// but not yet judged state never reaches disk.
pub(super) fn host_consume_then_judge(
    state: &mut CoordinatorState,
    consume: impl FnOnce(&mut CoordinatorState) -> Result<(), String>,
    judge: impl FnOnce(&mut CoordinatorState) -> Result<Option<PhaseVerdict>, String>,
    mut persist: impl FnMut(&CoordinatorState) -> Result<(), String>,
) -> Result<Option<PhaseVerdict>, String> {
    consume(state)?;
    let verdict = judge(state)?;
    persist(state)?;
    Ok(verdict)
}
