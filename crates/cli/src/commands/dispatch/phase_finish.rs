//! The steps after the dispatch checks: the fix round guard and the loop log entries.

use super::*;
use pipeline::fix_round::{fix_round_guard, handoff_origin_phase, FixRoundGuard};
use pipeline::phase_failure::PhaseFailure;

/// Refuse a fix round whose affected files did not change, and accept a boundary repair that
/// passed its check.
pub(super) fn guard_fix_round(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    launched: &DispatchRun,
) -> Result<(), PhaseExit> {
    let workdir = &run.paths.workdir;
    let task_id = &assembled.task_id;
    let plan_log_source = &assembled.plan_log_source;
    let affected_paths = &assembled.affected_paths;
    let before_affected = &launched.before_affected;
    let outcome = &launched.outcome;
    let args = &launched.args;
    let dispatch_failure = &launched.dispatch_failure;
    let fix_origin = assembled
        .fix_authority
        .as_ref()
        .and_then(|authority| handoff_origin_phase(&authority.handoff_heading))
        .unwrap_or_default();
    if let Some(before) = before_affected.as_deref() {
        let after = fingerprint_affected_files(workdir, affected_paths);
        let terminal = outcome.terminal_state.as_ref().map(|state| state.as_str());
        let guard_error = match fix_round_guard(fix_origin, terminal, before, &after) {
            FixRoundGuard::Pass => None,
            FixRoundGuard::FixRoundNoChange => Some((
                "fix-round-no-change: affected implementation files were unchanged".to_string(),
                format!(
                    "gal pipeline: fix-round-no-change for task {task_id}: affected implementation files were unchanged"
                ),
            )),
            FixRoundGuard::BoundaryRepairTouchedScope => {
                match fix_round_boundary_verify(workdir, plan_log_source.as_deref(), task_id) {
                    Ok(summary) => {
                        let event = pipeline::loop_log::LoopEvent {
                            time: gal_foundation::time::now_timestamp(),
                            task: task_id.clone(),
                            phase: args.phase.as_str().to_string(),
                            role: args.phase.role().to_string(),
                            kind: "retry".to_string(),
                            level: pipeline::loop_log::LoopLevel::Info,
                            msg: format!(
                                "boundary-repair-touched-scope: accepted, the boundary check passed: {summary}"
                            ),
                            log_ptr: outcome
                                .log_path
                                .as_ref()
                                .map(|path| path.display().to_string()),
                        };
                        let dir = workdir
                            .join(".dev")
                            .join("pipeline")
                            .join(gal_foundation::time::utc_date_compact());
                        let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
                        eprintln!(
                            "gal pipeline: boundary-repair-touched-scope for task {task_id}: accepted, the boundary check passed"
                        );
                        None
                    }
                    Err(reason) => Some((
                        format!(
                            "boundary-repair-touched-scope: IMPLEMENT boundary repair changed allowlisted files and the boundary check did not pass: {reason}"
                        ),
                        format!(
                            "gal pipeline: boundary-repair-touched-scope for task {task_id}: IMPLEMENT boundary repair changed allowlisted files and the boundary check did not pass: {reason}"
                        ),
                    )),
                }
            }
        };
        if let Some((msg, stderr_line)) = guard_error {
            let now = gal_foundation::time::now_timestamp();
            let event = pipeline::loop_log::LoopEvent {
                time: now,
                task: task_id.clone(),
                phase: args.phase.as_str().to_string(),
                role: args.phase.role().to_string(),
                kind: "retry".to_string(),
                level: pipeline::loop_log::LoopLevel::Error,
                msg,
                log_ptr: outcome
                    .log_path
                    .as_ref()
                    .map(|path| path.display().to_string()),
            };
            let dir = workdir
                .join(".dev")
                .join("pipeline")
                .join(gal_foundation::time::utc_date_compact());
            let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
            eprintln!("{stderr_line}");
            return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
        }
    }
    Ok(())
}

/// Record the dispatch outcome in the loop log, best effort.
pub(super) fn log_dispatch_outcome(run: &PhaseRun, launched: &DispatchRun) {
    let workdir = &run.paths.workdir;
    let outcome = &launched.outcome;
    let args = &launched.args;
    // Loop-log the dispatch outcome: one structured event per terminal
    // state, written under the workdir's gitignored loop-log dir. This lives in
    // cli (not dispatch) because the crate DAG forbids `dispatch -> pipeline`.
    if let Some(state) = &outcome.terminal_state {
        let state_str = state.as_str();
        let (kind, level) = pipeline::loop_log::classify_dispatch(state_str);
        let now = gal_foundation::time::now_timestamp();
        let event = pipeline::loop_log::LoopEvent {
            time: now.clone(),
            task: args.task.clone(),
            phase: args.phase.as_str().to_string(),
            role: args.phase.role().to_string(),
            kind: kind.to_string(),
            level,
            msg: format!("dispatch {state_str} (exit {})", outcome.exit_code),
            log_ptr: outcome.log_path.as_ref().map(|p| p.display().to_string()),
        };
        let dir = workdir
            .join(".dev")
            .join("pipeline")
            .join(gal_foundation::time::utc_date_compact());
        let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event); // best-effort forensics
    }
}

/// Record a change of the execution prompt during the dispatch.
pub(super) fn log_prompt_mutation(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    launched: &DispatchRun,
) {
    let workdir = &run.paths.workdir;
    let task_id = &assembled.task_id;
    let plan_log_source = &assembled.plan_log_source;
    let prompt_snapshot = &launched.prompt_snapshot;
    let outcome = &launched.outcome;
    let args = &launched.args;
    // A third party changing the execution prompt during a dispatch is invisible
    // to the worktree containment check, which only fires on sibling worktrees.
    // Detect it here and keep the pre-dispatch bytes, so a silent loss becomes a
    // named, recoverable event. Deliberately outside the success guard below: a
    // failed dispatch can leave the file mutated too.
    if let (Some(snap), Some(prompt_path)) = (&prompt_snapshot, plan_log_source.as_deref()) {
        if let Ok(after_bytes) = std::fs::read(prompt_path) {
            if let Some(msg) = prompt_mutation_msg(snap, &after_bytes) {
                let now = gal_foundation::time::now_timestamp();
                let event = pipeline::loop_log::LoopEvent {
                    time: now,
                    task: task_id.clone(),
                    phase: args.phase.as_str().to_string(),
                    role: args.phase.role().to_string(),
                    kind: "prompt-mutated".to_string(),
                    level: pipeline::loop_log::LoopLevel::Error,
                    msg: msg.clone(),
                    log_ptr: outcome.log_path.as_ref().map(|p| p.display().to_string()),
                };
                let dir = workdir
                    .join(".dev")
                    .join("pipeline")
                    .join(gal_foundation::time::utc_date_compact());
                let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
                eprintln!("gal pipeline: task {task_id}: {msg}");
            }
        }
    }
}

/// The refusal of a recovery verification whose prompt no longer holds the bytes that the dispatch
/// was given. `current` is the prompt as it reads now, or `None` when it cannot be read.
pub(super) fn recovery_prompt_refusal(
    recovering: bool,
    current: Option<&[u8]>,
    snapshot: &[u8],
) -> Option<&'static str> {
    (recovering && current != Some(snapshot))
        .then_some("gal pipeline: recovery verification prompt changed before receipt placement")
}

/// Place the receipt that the dispatch produced into the execution prompt after a completed
/// dispatch. Returns the placement evidence of a recovery verification.
pub(super) fn write_back_receipt(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    launched: &DispatchRun,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    prompt_lease: &mut PipelinePromptLease,
) -> Result<Option<pipeline::report::EvidenceRecord>, PhaseExit> {
    let workdir = &run.paths.workdir;
    let spec = &assembled.spec;
    let task_id = &assembled.task_id;
    let effective_receipt = &assembled.effective_receipt;
    let plan_log_source = &assembled.plan_log_source;
    let args = &launched.args;
    let prompt_snapshot = &launched.prompt_snapshot;
    let recovery = &launched.recovery;
    let attempt_context = &launched.attempt_context;
    let outcome = &launched.outcome;
    let route = &launched.route;
    let dispatch_failure = &launched.dispatch_failure;
    let mut recovery_placement = None;
    if outcome.exit_code == 0
        && outcome
            .terminal_state
            .as_ref()
            .is_some_and(|state| state.as_str() == "completed")
    {
        if let Some(prompt_path) = plan_log_source.as_deref() {
            let prompt_bytes = match prompt_snapshot.as_ref() {
                Some(snapshot) => snapshot.bytes.clone(),
                None => {
                    let msg = format!(
                        "execution prompt snapshot is unavailable for '{}'",
                        prompt_path.display()
                    );
                    log_semantic_failure(
                        workdir,
                        task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return Err(failed_after(dispatch_failure, PhaseFailure::Executor));
                }
            };
            if pipeline::task_spec::is_writeback_in_scope(args.phase.as_str()) {
                let receipt_resolved = effective_receipt.as_ref().map(|receipt| {
                    let p = PathBuf::from(receipt);
                    if p.is_absolute() {
                        p
                    } else {
                        workdir.join(&p)
                    }
                });
                let Some(receipt_file) = receipt_resolved else {
                    let msg = "no receipt path resolved for in-scope phase".to_string();
                    log_semantic_failure(
                        workdir,
                        task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return Err(failed_after(dispatch_failure, PhaseFailure::Executor));
                };
                let Some(receipt_snapshot) = outcome.evidence.receipt_snapshot.as_ref() else {
                    let msg = format!(
                        "dispatch did not produce an integrity-checked receipt snapshot for '{}'",
                        receipt_file.display()
                    );
                    log_semantic_failure(
                        workdir,
                        task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return Err(failed_after(dispatch_failure, PhaseFailure::Executor));
                };
                let receipt_bytes = match attempt_receipt_bytes(receipt_snapshot, &receipt_file) {
                    Ok(bytes) => bytes,
                    Err(msg) => {
                        // A receipt changed after dispatch captured its evidence. Keep
                        // the prompt lease so a later attempt cannot turn stale evidence
                        // into a successful writeback.
                        if let Some(lease) = prompt_lease.0.as_mut() {
                            lease.retain();
                        }
                        log_semantic_failure(
                            workdir,
                            task_id,
                            args.phase.as_str(),
                            args.phase.role(),
                            &msg,
                            outcome.log_path.as_ref(),
                        );
                        eprintln!(
                            "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                        );
                        return Err(failed_after(dispatch_failure, PhaseFailure::Executor));
                    }
                };
                let derived = match repair.as_mut() {
                    Some(invocation) => match invocation.candidate(receipt_bytes) {
                        Ok((bytes, _)) => bytes,
                        Err(error) => {
                            let kind = match error {
                                pipeline::format_repair_text::RepairCandidateError::RoundsExhausted => {
                                    PhaseFailure::RepairRoundsExhausted
                                }
                                pipeline::format_repair_text::RepairCandidateError::Format(_) => {
                                    PhaseFailure::Format
                                }
                            };
                            let msg = error.to_string();
                            log_semantic_failure(
                                workdir,
                                task_id,
                                args.phase.as_str(),
                                args.phase.role(),
                                &msg,
                                outcome.log_path.as_ref(),
                            );
                            eprintln!(
                                "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                            );
                            return Err(failed_after(dispatch_failure, kind));
                        }
                    },
                    None => receipt_bytes.to_vec(),
                };
                let derived = match prepare_bounded_phase_receipt(
                    workdir,
                    prompt_path,
                    &prompt_bytes,
                    &derived,
                    args.phase.as_str(),
                    task_id,
                    Some(spec),
                ) {
                    Ok(derived) => derived,
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(failed_after(dispatch_failure, error.phase_failure()));
                    }
                };
                let rendered = match testback_render_writeback(
                    workdir,
                    prompt_path,
                    &prompt_bytes,
                    &derived,
                    args.phase.as_str(),
                    task_id,
                    Some(AUDIT_RECEIPT_FORMAT),
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        let msg = format!("rendering writeback payload failed: {e}");
                        log_semantic_failure(
                            workdir,
                            task_id,
                            args.phase.as_str(),
                            args.phase.role(),
                            &msg,
                            outcome.log_path.as_ref(),
                        );
                        eprintln!(
                            "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                        );
                        return Err(failed_after(dispatch_failure, PhaseFailure::Format));
                    }
                };

                if let Some(refusal) = recovery_prompt_refusal(
                    recovery.is_some(),
                    std::fs::read(prompt_path).ok().as_deref(),
                    &prompt_bytes,
                ) {
                    eprintln!("{refusal}");
                    return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
                }
                if let Some(candidate) = &recovery {
                    let Some(route) = route.as_ref() else {
                        eprintln!("gal pipeline: recovery dispatch route missing");
                        return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
                    };
                    let config = dispatch::run::build_local_spawn_config(route, args, spec, &[]);
                    if config.spec != *spec
                        && (!config.spec.is_empty() || !config.executor_args.contains(spec))
                    {
                        eprintln!(
                            "gal pipeline: recovery specification delivery cannot be verified"
                        );
                        return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
                    }
                    let native_spec_sha = format!("{:x}", Sha256::digest(config.spec.as_bytes()));
                    match candidate.prepare_placement(
                        attempt_context.attempt_token.as_deref().unwrap_or_default(),
                        spec,
                        &native_spec_sha,
                        &prompt_bytes,
                        &rendered,
                        outcome,
                    ) {
                        Ok(placement) => recovery_placement = Some(placement),
                        Err(error) => {
                            eprintln!(
                                "gal pipeline: recovery placement evidence rejected: {error}"
                            );
                            return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
                        }
                    }
                }
                if let Err(e) = atomic_prompt_write(prompt_path, &rendered) {
                    let msg = format!(
                        "failed to atomically write prompt file '{}': {e}",
                        prompt_path.display()
                    );
                    log_semantic_failure(
                        workdir,
                        task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return Err(failed_after(dispatch_failure, PhaseFailure::Executor));
                }
            }
        }
    }
    Ok(recovery_placement)
}

/// Release the prompt lease once the receipt is placed.
pub(super) fn release_phase_lease(
    prompt_lease: &mut PipelinePromptLease,
    launched: &DispatchRun,
) -> Result<(), PhaseExit> {
    let dispatch_failure = &launched.dispatch_failure;
    if let Some(lease) = prompt_lease.0.as_mut() {
        if let Err(error) = lease.release_confirmed() {
            eprintln!("gal pipeline: prompt lease cleanup remains unconfirmed: {error}");
            return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
        }
    }
    Ok(())
}

/// Publish the placement evidence of a recovery verification.
pub(super) fn publish_recovery_placement(
    launched: &DispatchRun,
    recovery_placement: Option<pipeline::report::EvidenceRecord>,
) -> Result<(), PhaseExit> {
    let recovery = &launched.recovery;
    let dispatch_failure = &launched.dispatch_failure;
    if let Some(candidate) = &recovery {
        let Some(placement) = recovery_placement else {
            eprintln!("gal pipeline: recovery verification did not place its receipt");
            return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
        };
        if let Err(error) = candidate.publish_placement(&placement) {
            eprintln!("gal pipeline: recovery placement evidence rejected: {error}");
            return Err(failed_after(dispatch_failure, PhaseFailure::Unclassified));
        }
    }
    Ok(())
}

/// The exit of the run: the dispatch exit code with the dispatch failure kind, if any.
pub(super) fn dispatch_exit(launched: DispatchRun) -> PhaseExit {
    let outcome = &launched.outcome;
    let code = match outcome.exit_code {
        0 => ExitCode::Success,
        1 => ExitCode::Error,
        2 => ExitCode::NotWired,
        _ => ExitCode::Error,
    };
    match launched.dispatch_failure {
        None => PhaseExit::success(code),
        Some(kind) => PhaseExit::failure(code, kind),
    }
}
