//! The host attempt step of a phase run: a host close, or the open of a host attempt.

use super::*;
use pipeline::phase_failure::PhaseFailure;

/// Close or open a host attempt. A close ends the run, and an open prepares the dispatch
/// arguments for the host launch.
pub(super) fn run_host_entry(
    run: &PhaseRun,
    assembled: &AssembledSpec,
    args: &mut dispatch::cli::DispatchArgs,
    prompt_snapshot: &Option<PromptSnapshot>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    regression_driver: &mut Option<&mut RegressionDriver>,
    host_route_request: Option<dispatch::cli::OneShotRouteRequest>,
) -> Result<(), PhaseExit> {
    let host_dispatch = run.flags.host_dispatch;
    let close_attempt = &run.flags.close_attempt;
    let host_session = &run.flags.host_session;
    let tier_override = run.flags.tier_override;
    let tier_reason = run.flags.tier_reason.clone();
    let workdir = &run.paths.workdir;
    let attempt_token = run.attempt_token;
    let task_id = &assembled.task_id;
    let spec = &assembled.spec;
    let effective_receipt = &assembled.effective_receipt;
    let prompt_path = assembled.plan_log_source.as_deref();
    if host_dispatch || close_attempt.is_some() {
        let Some(prompt_path) = prompt_path else {
            eprintln!("gal pipeline: host dispatch requires a plan-scoped prompt");
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        };
        let pin = match read_preflight_pin(workdir, prompt_path) {
            Ok(pin) => pin,
            Err(_) => {
                eprintln!(
                    "gal pipeline: host dispatch requires a valid canonical preflight receipt"
                );
                return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
            }
        };
        let host = match pin.host.as_deref() {
            Some(host) => host,
            None => {
                eprintln!("gal pipeline: preflight receipt does not pin a host");
                return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
            }
        };
        let scope = match resolve_scope(prompt_path) {
            Ok(scope) => scope,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        };
        let task_scope_dir = workdir.join(".dev/pipeline").join(&scope).join(task_id);
        if let Some(attempt_id) = close_attempt.as_deref() {
            let coordinator = workdir
                .join(".dev/pipeline")
                .join(&scope)
                .join("coordinator.json");
            if coordinator.exists() {
                eprintln!(
                    "gal pipeline: legacy close cannot consume coordinator-owned host attempts"
                );
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
            let mut placement =
                |bytes: &[u8]| -> Result<(), dispatch::run::HostAttemptPlacementFailure> {
                    // Only test and audit place a receipt in the prompt. Implement delivers its
                    // result as the worktree change, matching the guarded driver close.
                    if !pipeline::task_spec::is_writeback_in_scope(args.phase.as_str()) {
                        return Ok(());
                    }
                    let manifest_path =
                        dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                            &task_scope_dir,
                            attempt_id,
                        )
                        .map_err(|error| rejected_host_placement(error.to_string()))?;
                    let manifest = dispatch::host_attempt_state::HostAttemptState::load(
                        &manifest_path,
                        attempt_id,
                    )
                    .map_err(|error| rejected_host_placement(error.to_string()))?;
                    let snapshot = std::fs::read(&manifest.snapshot_path)
                        .map_err(|error| rejected_host_placement(error.to_string()))?;
                    if Some(format!("{:x}", Sha256::digest(&snapshot))) != manifest.snapshot_sha256
                    {
                        return Err(rejected_host_placement(
                            "persisted prompt snapshot digest mismatch",
                        ));
                    }
                    let derived = match repair.as_mut() {
                        Some(invocation) => {
                            invocation
                                .candidate(bytes)
                                .map_err(rejected_host_placement)?
                                .0
                        }
                        None => bytes.to_vec(),
                    };
                    let derived = validate_bounded_host_receipt(&manifest, &snapshot, &derived)
                        .map_err(rejected_host_placement)?;
                    observe_host_phase(&manifest, bytes).map_err(rejected_host_placement)?;
                    let rendered = testback_render_writeback(
                        workdir,
                        prompt_path,
                        &snapshot,
                        &derived,
                        args.phase.as_str(),
                        task_id,
                        manifest.receipt_format,
                    )
                    .map_err(rejected_host_placement)?;
                    atomic_prompt_write(prompt_path, &rendered)
                        .map_err(|e| uncertain_host_placement(e.to_string()))
                };
            return Err(pre_dispatch_exit(close_legacy_host_attempt(
                workdir,
                &task_scope_dir,
                task_id,
                args.phase.as_str(),
                host,
                host_session.as_deref().unwrap_or(""),
                attempt_id,
                &mut placement,
            )));
        }
        if !host_dispatch
            || (pin.dispatch_mode != pipeline::preflight_pin::DispatchMode::HostSubagent
                && !(pin.dispatch_mode == pipeline::preflight_pin::DispatchMode::Routed
                    && args.phase == dispatch::stage::Phase::Test
                    && eligible_legacy_host_test(workdir, prompt_path, &task_scope_dir, task_id)))
        {
            eprintln!(
                "gal pipeline: host open requires --dispatch host-subagent and a host-subagent preflight pin"
            );
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        let Some(snapshot) = prompt_snapshot.as_ref() else {
            eprintln!("gal pipeline: mandatory prompt backup snapshot could not be created");
            return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
        };
        if let Some(driver) = regression_driver.as_deref_mut() {
            driver.mark_fix_boundary();
        }
        if let Err(code) = prepare_legacy_host_open(
            args,
            workdir,
            &task_scope_dir,
            prompt_path,
            task_id,
            host,
            pin.run_id,
            attempt_token,
            snapshot,
            spec,
            effective_receipt.as_deref(),
            tier_override,
            tier_reason,
            host_route_request,
        ) {
            return Err(pre_dispatch_exit(code));
        }
    }
    Ok(())
}
