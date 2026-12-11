//! The steps that prepare the dispatch: the fix replay claim and the dispatch arguments.

use super::*;
use pipeline::fix_round::stable_fix_authority_fingerprint;
use pipeline::phase_failure::PhaseFailure;

/// Claim the fix replay for a `--fix` run. A run that replays an unchanged authority ends here.
pub(super) fn claim_fix_replay(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    regression_driver: &mut Option<&mut RegressionDriver>,
) -> Result<(), PhaseExit> {
    let phase = &run.flags.phase;
    let fix_mode = run.flags.fix_mode;
    let host_dispatch = run.flags.host_dispatch;
    let close_attempt = &run.flags.close_attempt;
    let workdir = &run.paths.workdir;
    let plan_log_source = &assembled.plan_log_source;
    let task_id = &assembled.task_id;
    let fix_authority = &assembled.fix_authority;
    let affected_paths = &assembled.affected_paths;
    // A host close needs no `--fix` and must not consume the fingerprint again.
    if fix_mode && close_attempt.is_none() {
        let Some(plan_source) = plan_log_source.as_deref() else {
            eprintln!("gal pipeline: --fix requires a plan-scoped prompt or source plan");
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        };
        let Some(authority) = fix_authority.as_ref() else {
            eprintln!("gal pipeline: fix-mode stable authority inputs were not assembled");
            return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
        };
        let fingerprint = stable_fix_authority_fingerprint(authority);
        let replay_path = match resolve_receipt_path(
            Some(plan_source),
            Some(task_id),
            format!("{task_id}-{phase}.sha256"),
        ) {
            Ok(path) => workdir.join(path),
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        };
        let recovery = regression_driver
            .as_deref()
            .is_some_and(|driver| driver.fix_successor.is_some());
        let recorded = fix_fingerprint_recorded(&replay_path, &fingerprint);
        let released = fix_replay_released(
            regression_driver
                .as_deref()
                .and_then(|driver| driver.fix_release.as_ref()),
            &fingerprint,
            task_id,
        );
        if let Some(driver) = regression_driver.as_deref_mut() {
            driver.fix_fingerprint = Some(fingerprint.clone());
        }
        if recorded && !recovery && !released {
            eprintln!(
                "gal pipeline: fix-mode replay refused for task {task_id} phase {phase}: stable authority fingerprint is unchanged"
            );
            return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
        }
        if recovery && !recorded {
            eprintln!(
                "gal pipeline: fix recovery refused for task {task_id} phase {phase}: stable authority fingerprint differs from the predecessor"
            );
            return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
        }
        if let Some(driver) = regression_driver.as_deref_mut() {
            let claimed = fix_operation_binding(
                workdir,
                plan_source,
                task_id,
                driver.attempt_phase(),
                &fingerprint,
                affected_paths,
            )
            .and_then(|binding| {
                driver.begin_fix_operation(workdir, plan_source, task_id, binding, host_dispatch)
            });
            if let Err(error) = claimed {
                eprintln!("gal pipeline: fix operation claim failed: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
        match persist_fix_fingerprint(&replay_path, &fingerprint) {
            Ok(true) if !recovery && !released => {
                eprintln!(
                    "gal pipeline: fix-mode replay refused for task {task_id} phase {phase}: stable authority fingerprint is unchanged"
                );
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!(
                    "gal pipeline: failed to persist replay fingerprint '{}': {error}",
                    replay_path.display()
                );
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
        #[cfg(test)]
        if let Err(error) = recovery_stage("fix fingerprint saved") {
            eprintln!("gal pipeline: {error}");
            return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
        }
    }
    Ok(())
}

/// Build the dispatch arguments and the prompt snapshot of the run.
pub(super) fn build_dispatch_args(
    run: &PhaseRun,
    assembled: &mut AssembledSpec,
) -> Result<(dispatch::cli::DispatchArgs, Option<PromptSnapshot>), PhaseExit> {
    let phase = &run.flags.phase;
    let host_dispatch = run.flags.host_dispatch;
    let close_attempt = &run.flags.close_attempt;
    let workdir = &run.paths.workdir;
    let input_kind = run.paths.input_kind;
    let input_path = &run.paths.input_path;
    let task_id = &assembled.task_id;
    let effective_receipt = &assembled.effective_receipt;
    let plan_log_source = &assembled.plan_log_source;
    let raw_date = &assembled.raw_date;
    // Run the dispatch in-process via the dispatch library — the single `gal`
    // binary is self-contained and does not depend on a separate `gal-dispatch`
    // executable (which is not in the end-user release artifact). The safety
    // gate lives in `dispatch::run::run_dispatch`.
    let mut raw_args = vec![
        "--phase".to_string(),
        phase.clone(),
        "--task".to_string(),
        task_id.clone(),
        "--workdir".to_string(),
        workdir.display().to_string(),
    ];
    if let Some(ref receipt) = effective_receipt {
        // Resolve a relative receipt against workdir so verification matches where the
        // executor (which runs with cwd = workdir) writes it, regardless of gal's own cwd.
        let receipt_resolved = {
            let p = PathBuf::from(&receipt);
            if p.is_absolute() {
                p
            } else {
                workdir.join(&p)
            }
        };
        raw_args.push("--receipt".to_string());
        raw_args.push(receipt_resolved.display().to_string());
    }

    let mut args = match dispatch::cli::parse_args(&raw_args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gal pipeline: {e}");
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
    };

    // A Prompt/SourcePlan pipeline input derives a plan slug and reuses the
    // existing (programmatic-only) `DispatchArgs.log_dir_override` to scope executor
    // logs under that plan. Raw/direct dispatch (`plan_log_source` is `None`) keeps
    // the default unscoped log location unchanged. No new flag.
    //
    // A `.dev/research/<slug>.md` RawSpec input scopes its executor-log directory
    // the same way, but through this dedicated variable rather than `plan_log_source`
    // itself — `plan_log_source` also gates prompt-snapshot/mutation-detection,
    // phase-writeback file mutation, and `--fix` replay-fingerprint gating below,
    // none of which apply to a research note.
    let receipt_log_scope_source =
        if matches!(input_kind, PipelineInput::RawSpec) && research_scope_source(input_path) {
            Some(input_path.clone())
        } else {
            plan_log_source.clone()
        };
    args.log_dir_override = match raw_date.as_deref() {
        Some(date) => Some(
            workdir
                .join(".dev")
                .join("pipeline")
                .join(date)
                .join("test-direct"),
        ),
        None => match resolve_log_dir_override(
            workdir,
            receipt_log_scope_source.as_deref(),
            Some(task_id),
        ) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        },
    };
    // Ensure the scoped executor-log directory exists as soon as it is resolved,
    // not only once a dispatch attempt reaches `write_started_marker`: a dispatch
    // that returns before ever spawning (e.g. `executor-unavailable`) still needs
    // the scope's directory to exist for callers (tests, tooling) that key off its
    // presence. Best-effort — a create failure here is surfaced later by the
    // dispatch itself when it tries to write into the same directory.
    if let Some(dir) = &args.log_dir_override {
        let _ = std::fs::create_dir_all(dir);
    }

    // Carry the resolved contract provenance (path + tier) into dispatch so
    // markers and executor-log headers record which source served the contract.
    // `None` for raw/direct dispatch keeps its byte-compatible marker/log shape.
    args.contract_provenance = assembled.provenance.take();
    let prompt_snapshot = if close_attempt.is_some() {
        None
    } else {
        plan_log_source.as_deref().and_then(|p| {
            if host_dispatch {
                capture_prompt_snapshot(workdir, p, task_id, args.phase.as_str())
            } else {
                snapshot_prompt(workdir, p, task_id, args.phase.as_str())
            }
        })
    };
    Ok((args, prompt_snapshot))
}

/// The line that a run prints when it reuses the implementation recovery evidence of `phase`.
pub(super) fn reuse_line(phase: &str) -> String {
    format!("Reused implementation recovery {phase} evidence")
}

/// Decide whether a test or audit run reuses implementation recovery evidence or binds a recovery
/// candidate to the spec. A reused run ends here.
pub(super) fn admit_recovery(
    run: &PhaseRun,
    assembled: &mut AssembledSpec,
    args: &dispatch::cli::DispatchArgs,
    prompt_lease: &mut PipelinePromptLease,
) -> Result<Option<Box<crate::commands::implementation_recovery::CandidateVerification>>, PhaseExit>
{
    let host_dispatch = run.flags.host_dispatch;
    let close_attempt = &run.flags.close_attempt;
    let workdir = &run.paths.workdir;
    let task_id = &assembled.task_id;
    let spec = &mut assembled.spec;
    let prompt_path = assembled.plan_log_source.as_deref();
    let recovery = if let Some(prompt) =
        prompt_path.filter(|_| matches!(args.phase.as_str(), "test" | "audit"))
    {
        let routed_local = !host_dispatch
            && close_attempt.is_none()
            && run.owns_custody
            && prompt_lease.0.is_some()
            && expected_dispatch_route(args, run.one_shot_route)
                .is_some_and(|route| route.ssh_target.is_none() && route.remote_workdir.is_none());
        match crate::commands::implementation_recovery::admit_verification(
            workdir,
            prompt,
            task_id,
            args.phase.as_str(),
            routed_local,
        ) {
            Ok(crate::commands::implementation_recovery::VerificationAdmission::Ordinary) => None,
            Ok(crate::commands::implementation_recovery::VerificationAdmission::Reuse) => {
                if let Some(lease) = prompt_lease.0.as_mut() {
                    if let Err(error) = lease.release_confirmed() {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                }
                println!("{}", reuse_line(args.phase.as_str()));
                return Err(PhaseExit::success(ExitCode::Success));
            }
            Ok(crate::commands::implementation_recovery::VerificationAdmission::Candidate(
                candidate,
            )) => {
                candidate.bind_spec(spec);
                Some(candidate)
            }
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
    } else {
        None
    };
    Ok(recovery)
}

/// Bind the phase evidence capture to the prompt. A close needs none.
pub(super) fn prepare_phase_capture(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    args: &dispatch::cli::DispatchArgs,
) -> Result<Option<PhaseEvidenceCapture>, PhaseExit> {
    let host_dispatch = run.flags.host_dispatch;
    let close_attempt = &run.flags.close_attempt;
    let workdir = &run.paths.workdir;
    let attempt_token = run.attempt_token;
    let task_id = &assembled.task_id;
    let prompt_path = assembled.plan_log_source.as_deref();
    let phase_capture = if close_attempt.is_none() {
        match prompt_path
            .map(|prompt| {
                let expect_workdir_observation = !host_dispatch
                    && matches!(
                        args.phase,
                        dispatch::stage::Phase::Test | dispatch::stage::Phase::Audit
                    )
                    && expected_dispatch_route(args, run.one_shot_route).is_some_and(|route| {
                        route.ssh_target.is_none() && route.remote_workdir.is_none()
                    });
                PhaseEvidenceCapture::prepare(
                    workdir,
                    prompt,
                    task_id,
                    args.phase.as_str(),
                    attempt_token,
                    expect_workdir_observation,
                )
            })
            .transpose()
        {
            Ok(capture) => capture.flatten(),
            Err(error) => {
                eprintln!("gal pipeline: phase evidence binding failed: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
    } else {
        None
    };
    Ok(phase_capture)
}
