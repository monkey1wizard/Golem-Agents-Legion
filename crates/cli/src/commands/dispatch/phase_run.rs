//! The dispatch launch of a phase run and the checks that follow it: the host open result, the
//! phase evidence and the prompt lease.

use super::*;
use pipeline::phase_failure::{dispatch_result_failure, route_unresolvable_reason, PhaseFailure};

/// What the launch step needs from the earlier steps.
pub(super) struct DispatchInputs {
    pub(super) args: dispatch::cli::DispatchArgs,
    pub(super) prompt_snapshot: Option<PromptSnapshot>,
    pub(super) recovery:
        Option<Box<crate::commands::implementation_recovery::CandidateVerification>>,
    pub(super) phase_capture: Option<PhaseEvidenceCapture>,
}

/// The launched dispatch with the inputs that the later steps read.
pub(super) struct DispatchRun {
    pub(super) args: dispatch::cli::DispatchArgs,
    pub(super) prompt_snapshot: Option<PromptSnapshot>,
    pub(super) recovery:
        Option<Box<crate::commands::implementation_recovery::CandidateVerification>>,
    pub(super) phase_capture: Option<PhaseEvidenceCapture>,
    pub(super) attempt_context: AttemptContext,
    pub(super) outcome: dispatch::run::DispatchOutcome,
    pub(super) route: Option<dispatch::routing::RouteEntry>,
    pub(super) before_affected: Option<String>,
    pub(super) dispatch_failure: Option<PhaseFailure>,
}

/// The phase exit of a failed payload check. A dispatch failure keeps its own kind.
pub(super) fn failed_after(
    dispatch_failure: &Option<PhaseFailure>,
    kind: PhaseFailure,
) -> PhaseExit {
    PhaseExit::failure(ExitCode::Error, dispatch_failure.clone().unwrap_or(kind))
}

/// Launch the dispatch and record its usage.
pub(super) fn launch_dispatch(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    inputs: DispatchInputs,
    prompt_lease: &mut PipelinePromptLease,
    regression_driver: &mut Option<&mut RegressionDriver>,
) -> Result<DispatchRun, PhaseExit> {
    let DispatchInputs {
        args,
        prompt_snapshot,
        recovery,
        phase_capture,
    } = inputs;
    let fix_mode = run.flags.fix_mode;
    let host_dispatch = run.flags.host_dispatch;
    let workdir = &run.paths.workdir;
    let custody = run.custody;
    let spec = &assembled.spec;
    let plan_log_source = &assembled.plan_log_source;
    let affected_paths = &assembled.affected_paths;
    let attempt_context = AttemptContext {
        attempt_token: Some(run.attempt_token.to_string()),
        canonical_prompt: plan_log_source.clone(),
        ..AttemptContext::default()
    };
    let attempt_context = run
        .one_shot_route
        .cloned()
        .map(|binding| attempt_context.clone().with_routed_binding(binding))
        .unwrap_or(attempt_context);
    let before_affected = fix_mode.then(|| fingerprint_affected_files(workdir, affected_paths));
    if host_dispatch {
        if let Some(mut lease) = prompt_lease.0.take() {
            if let Err(error) = lease.release_confirmed() {
                eprintln!("gal pipeline: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
    }
    if let Some(driver) = regression_driver.as_deref_mut() {
        driver.mark_fix_boundary();
        driver.provider_not_launched = false;
    }
    let (outcome, route, selected) = run_expected_dispatch(
        &args,
        spec,
        Some(&attempt_context),
        plan_log_source.as_deref(),
        attempt_context.attempt_token.as_deref().unwrap_or_default(),
        custody,
    );
    if let Some(capture) = &phase_capture {
        if let Err(error) = capture.observe_workdir(&outcome) {
            eprintln!("gal pipeline: workdir observation publication failed: {error}");
        }
    }
    capture_dispatch_usage(
        &args,
        Some(&attempt_context),
        route.as_ref(),
        plan_log_source.as_deref(),
        attempt_context.attempt_token.as_deref().unwrap_or_default(),
        &outcome,
        selected.as_ref(),
    );
    // Judgment order: the dispatch result and terminal state come before every
    // payload check, so a failed executor keeps its dispatch kind when a later
    // payload check also rejects.
    let dispatch_failure = dispatch_result_failure(
        outcome.exit_code,
        outcome.terminal_state.as_ref().map(|state| state.as_str()),
        outcome.reason.as_deref(),
        host_dispatch,
    );
    Ok(DispatchRun {
        args,
        prompt_snapshot,
        recovery,
        phase_capture,
        attempt_context,
        outcome,
        route,
        before_affected,
        dispatch_failure,
    })
}

/// End the run when a host open failed or published its close instruction.
pub(super) fn check_host_open_result(
    run: &PhaseRun,
    launched: &DispatchRun,
) -> Result<(), PhaseExit> {
    let host_dispatch = run.flags.host_dispatch;
    let custody = run.custody;
    let outcome = &launched.outcome;
    let args = &launched.args;
    if host_dispatch && outcome.exit_code != 0 {
        eprintln!(
            "gal pipeline: host open failed: {}",
            outcome.reason.as_deref().unwrap_or("unknown")
        );
        let kind = route_unresolvable_reason(outcome.reason.as_deref(), true)
            .map(PhaseFailure::RouteUnresolvable)
            .unwrap_or(PhaseFailure::Unclassified);
        return Err(PhaseExit::failure(ExitCode::Error, kind));
    }
    if host_dispatch && outcome.exit_code == 0 && outcome.terminal_state.is_none() {
        let Some(options) = args.host_attempt.as_ref() else {
            return Err(PhaseExit::failure(
                ExitCode::Error,
                PhaseFailure::Unclassified,
            ));
        };
        let Some(manifest) = options.state.as_ref() else {
            return Err(PhaseExit::failure(
                ExitCode::Error,
                PhaseFailure::Unclassified,
            ));
        };
        if manifest.profile == "codex_stop_v1" {
            if let Err(error) = super::host_checkpoint::publish_host_checkpoint(
                custody.expect("guarded host entry holds operation custody"),
                manifest,
            ) {
                eprintln!("gal pipeline: host checkpoint publication failed: {error}");
                return Err(PhaseExit::failure(
                    ExitCode::Error,
                    PhaseFailure::Unclassified,
                ));
            }
        } else {
            println!(
                "CLOSE: gal pipeline {} --task {} --phase {} --close {} --session <session_ref>",
                manifest.prompt.display(),
                manifest.task,
                manifest.phase,
                manifest.attempt_id
            );
        }
        return Err(PhaseExit::success(ExitCode::Success));
    }
    Ok(())
}

/// Check the phase evidence of the receipt that the dispatch produced.
pub(super) fn check_phase_evidence(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    launched: &DispatchRun,
) -> Result<(), PhaseExit> {
    let workdir = &run.paths.workdir;
    let spec = &assembled.spec;
    let task_id = &assembled.task_id;
    let plan_log_source = &assembled.plan_log_source;
    let phase_capture = &launched.phase_capture;
    let prompt_snapshot = &launched.prompt_snapshot;
    let outcome = &launched.outcome;
    let args = &launched.args;
    let dispatch_failure = &launched.dispatch_failure;
    if let Some(capture) = &phase_capture {
        let raw = outcome
            .evidence
            .receipt_snapshot
            .as_ref()
            .map(|snapshot| snapshot.bytes.as_slice())
            .unwrap_or_default();
        if let Some(source) = plan_log_source.as_deref() {
            let Some(snapshot) = prompt_snapshot.as_ref() else {
                eprintln!("gal pipeline: missing prompt snapshot before phase evidence");
                return Err(failed_after(dispatch_failure, PhaseFailure::Executor));
            };
            if let Err(error) = prepare_bounded_phase_receipt(
                workdir,
                source,
                &snapshot.bytes,
                raw,
                args.phase.as_str(),
                task_id,
                Some(spec),
            ) {
                eprintln!("gal pipeline: phase evidence rejected: {error}");
                return Err(failed_after(dispatch_failure, error.phase_failure()));
            }
        }
        if let Err(error) = capture.observe(workdir, raw) {
            eprintln!("gal pipeline: phase evidence rejected: {error}");
            return Err(failed_after(dispatch_failure, error.kind.clone()));
        }
    }
    #[cfg(test)]
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    Ok(())
}

/// Keep the prompt lease when the dispatch could not confirm its cleanup. A dispatch that
/// was refused before any provider started left nothing to clean up, so its lease is
/// released on return.
pub(super) fn retain_unconfirmed_lease(
    prompt_lease: &mut PipelinePromptLease,
    launched: &DispatchRun,
) {
    let outcome = &launched.outcome;
    if !outcome.evidence.provider_never_started()
        && !matches!(
            outcome.evidence.cleanup,
            dispatch::dispatch::CleanupDisposition::Confirmed
        )
    {
        if let Some(lease) = prompt_lease.0.as_mut() {
            lease.retain();
        }
    }
}
