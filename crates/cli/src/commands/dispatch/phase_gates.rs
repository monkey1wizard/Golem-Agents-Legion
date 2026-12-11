//! The gates between the task spec and the dispatch: the test and audit entries and the agent
//! contract check.

use super::*;
use pipeline::phase_failure::PhaseFailure;

/// Run the entry checks of the test phase: the differential refusal, the direct test entry, the
/// bounded selection and the thin host receipt. A returned exit ends the run.
pub(super) fn run_test_entry(
    run: &PhaseRun,
    assembled: &mut AssembledSpec,
    prompt_lease: &mut PipelinePromptLease,
    regression_driver: &mut Option<&mut RegressionDriver>,
) -> Result<(), PhaseExit> {
    let phase = &run.flags.phase;
    let close_attempt = &run.flags.close_attempt;
    let host_dispatch = run.flags.host_dispatch;
    let input_kind = run.paths.input_kind;
    let workdir = &run.paths.workdir;
    let custody = run.custody;
    let attempt_token = run.attempt_token;
    let plan_log_source = &assembled.plan_log_source;
    let task_id = &assembled.task_id;
    let spec = &mut assembled.spec;
    if phase == "test" && close_attempt.is_none() && input_kind != PipelineInput::RawSpec {
        if let Some(source) = plan_log_source.as_deref() {
            let text = std::fs::read_to_string(source).unwrap_or_default();
            let bounded = match pipeline::task_spec::acceptance_mode(&text, task_id) {
                Ok(Some(pipeline::task_spec::AcceptanceMode::Differential)) => {
                    eprintln!(
                        "gal pipeline: scope-gap: versioned differential requires paired execution provenance; final-only results cannot establish red-proof"
                    );
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
                Ok(mode) => mode.is_some(),
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            if !bounded {
                match crate::commands::documentation_verification::direct_test_entry(
                    custody.expect("plan entry holds operation custody"),
                    workdir,
                    source,
                    &text,
                    task_id,
                ) {
                    Ok(true) => return Err(PhaseExit::success(ExitCode::Success)),
                    Ok(false) => {}
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                }
            }
            if bounded && host_dispatch {
                prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
                    workdir,
                    source,
                    None,
                    attempt_token,
                ) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                };
            }
            let identity = regression_identity(workdir, source);
            let (run_id, execution_binding) = match identity {
                Ok(identity) => identity,
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            if !regression_driver
                .as_ref()
                .is_some_and(|driver| driver.skip_regressions)
            {
                if let Err(error) = run_task_regressions(
                    workdir,
                    source,
                    task_id,
                    &run_id,
                    &execution_binding,
                    regression_driver.as_deref_mut(),
                    None,
                ) {
                    eprintln!("gal pipeline: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            }
            let final_commit = text
                .split_once("## Status")
                .and_then(|(_, status)| {
                    status.lines().find_map(|line| {
                        line.trim()
                            .strip_prefix("Task Final Commit:")
                            .map(str::trim)
                    })
                })
                .unwrap_or_default()
                .to_owned();
            let entry_evidence =
                match engine_entry_evidence(workdir, source, task_id, &final_commit) {
                    Ok(evidence) => evidence.unwrap_or_default(),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                };
            if !bounded && !entry_evidence.is_empty() {
                spec.push_str(&format!(
                    "
## Executed Acceptance Selection

{entry_evidence}
Cite this completed entry run in the receipt instead of rerunning its units.
"
                ));
            }
            if bounded {
                let selection = resolve_receipt_path(
                    Some(source),
                    Some(task_id),
                    "bounded-selection.current.json",
                )
                .map_err(|e| e.to_string())
                .and_then(|path| {
                    std::fs::read_to_string(workdir.join(path)).map_err(|e| e.to_string())
                });
                match selection {
                    Ok(selection) => match bounded_spec_arrays(workdir, source, task_id, &selection) {
                        Ok(arrays) => spec.push_str(&format!("\n## Executed Acceptance Selection\n\n{entry_evidence}\nBounded Selection: {selection}\n\n{arrays}\n\nReuse the immutable result references in this manifest after independently checking TP coverage. Copy the Bounded Selection field unchanged into the receipt. Set Acceptance Evidence selected and completed to the selected array above. Report concrete missing coverage instead of rerunning valid units.\n")),
                        Err(error) => { eprintln!("gal pipeline: {error}"); return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused)); }
                    },
                    Err(error) => { eprintln!("gal pipeline: {error}"); return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused)); }
                }
            }
            if host_dispatch
                && run.one_shot_route.is_none()
                && thin_host_pin(workdir, source)
                && !thin_test_exception(&text, task_id)
            {
                let receipt = match thin_gal_receipt(workdir, source, task_id, bounded) {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                };
                let rendered =
                    match thin_render_writeback(workdir, source, &text, task_id, &receipt) {
                        Ok(rendered) => rendered,
                        Err(error) => {
                            eprintln!("gal pipeline: {error}");
                            return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                        }
                    };
                if let Err(error) = atomic_prompt_write(source, &rendered) {
                    eprintln!("gal pipeline: failed to write the TEST receipt: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
                if let Some(lease) = prompt_lease.0.as_mut() {
                    if let Err(error) = lease.release_confirmed() {
                        eprintln!(
                            "gal pipeline: prompt lease cleanup remains unconfirmed: {error}"
                        );
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                }
                println!("TEST_RECEIPT: gal-test-entry task={task_id}");
                return Err(PhaseExit::success(ExitCode::Success));
            }
        }
    }
    Ok(())
}

/// Refuse an audit that the plan state does not allow to open or continue.
pub(super) fn refuse_audit_entry(
    run: &PhaseRun,
    assembled: &AssembledSpec,
) -> Result<(), PhaseExit> {
    let phase = &run.flags.phase;
    let close_attempt = &run.flags.close_attempt;
    let abandon_attempt = &run.flags.abandon_attempt;
    let workdir = &run.paths.workdir;
    let plan_log_source = &assembled.plan_log_source;
    let task_id = &assembled.task_id;
    if phase == "audit" {
        if let Some(source) = plan_log_source.as_deref() {
            let text = std::fs::read_to_string(source).unwrap_or_default();
            let opening = close_attempt.is_none() && abandon_attempt.is_none();
            if let Some(line) = audit_entry_refusal(workdir, source, &text, task_id, opening) {
                eprintln!("{line}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
    }
    Ok(())
}

/// Refuse a spec whose agent contract reference cannot be read under the working directory.
pub(super) fn check_agent_contract(
    run: &PhaseRun,
    assembled: &AssembledSpec,
) -> Result<(), PhaseExit> {
    let workdir = &run.paths.workdir;
    let spec = &assembled.spec;
    // Agent-contract self-sufficiency guard: a spec's `## Agent Contract`
    // section points the executor at an external contract file. Copilot's
    // `--no-custom-instructions` slimming removes the generated rules context, so
    // the spec + that referenced contract are the whole contract. Verify the
    // referenced path exists and is readable under the workdir before dispatch —
    // never dispatch a spec chasing a dangling contract reference.
    if let Err(msg) = verify_agent_contract(spec, workdir) {
        eprintln!("gal pipeline: {msg}");
        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
    }
    Ok(())
}
