use super::*;
use pipeline::phase_failure::PhaseFailure;

/// How a `gal pipeline` invocation continues after its first checks.
pub(super) enum EntryRoute {
    /// The invocation ended in the entry checks.
    Exit(PhaseExit),
    /// The invocation asks for the guarded task driver, which lives above dispatch.
    Guarded {
        args: Vec<String>,
        one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    },
    /// The invocation runs a dispatch phase.
    Phase {
        args: Vec<String>,
        one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
        host_route_request: Option<dispatch::cli::OneShotRouteRequest>,
    },
}

/// The routing checks at the head of a pipeline invocation. They read no plan state and
/// start no work, so the caller decides who runs the guarded driver.
pub(super) fn route_pipeline_entry(
    args: &[String],
    repair_present: bool,
    mut one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody_present: bool,
) -> EntryRoute {
    if args.iter().any(|arg| arg == "--abandon-routed") {
        return EntryRoute::Exit(run_abandon_routed(
            args,
            repair_present,
            one_shot_route.is_some(),
            custody_present,
        ));
    }
    let recovery_requested = args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--recover-attempt" | "--recovery-evidence"));
    if recovery_requested {
        if args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "--executor"
                    | "--model"
                    | "--effort"
                    | "--close"
                    | "--abandon"
                    | "--recover-missing-leases"
            )
        }) {
            eprintln!(
                "gal pipeline: recovery cannot be combined with route overrides, close, or abandon"
            );
            return EntryRoute::Exit(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        return EntryRoute::Guarded {
            args: args.to_vec(),
            one_shot_route,
        };
    }
    let (mut args, route_request) = match extract_pipeline_route_options(args) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return EntryRoute::Exit(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
    };
    let mut host_route_request = None;
    if one_shot_route.is_none() {
        if let Some(request) = route_request {
            let existing_host_dispatch = args
                .windows(2)
                .any(|pair| pair[0] == "--dispatch" && pair[1] == "host-subagent");
            if request.executor.is_none()
                && (request.host_subagent.is_some() || existing_host_dispatch)
            {
                if phase_arg(&args).eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
                    eprintln!(
                        "gal pipeline: finalize-review accepts routed one-shot overrides only"
                    );
                    return EntryRoute::Exit(PhaseExit::failure(
                        ExitCode::Usage,
                        PhaseFailure::Refused,
                    ));
                }
                if request.host_subagent.is_some() && !existing_host_dispatch {
                    args.extend(["--dispatch".into(), "host-subagent".into()]);
                }
                host_route_request = Some(request);
            } else {
                let routing = dispatch::routing::load_routing_default();
                let phase_name = phase_arg(&args);
                if phase_name.eq_ignore_ascii_case("converge") {
                    eprintln!("gal pipeline: converge does not accept one-shot route options");
                    return EntryRoute::Exit(PhaseExit::failure(
                        ExitCode::Usage,
                        PhaseFailure::Refused,
                    ));
                }
                let phase = match if phase_name.eq_ignore_ascii_case("fix")
                    && args.iter().any(|arg| arg == "--require-codex-stop-v1")
                {
                    Ok(dispatch::stage::Phase::Implement)
                } else {
                    dispatch::stage::Phase::from_str(phase_name)
                } {
                    Ok(phase) => phase,
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return EntryRoute::Exit(PhaseExit::failure(
                            ExitCode::Usage,
                            PhaseFailure::Refused,
                        ));
                    }
                };
                let mut request = request;
                if request.executor.is_none() {
                    let Some(effective) = routing.get(phase.role()) else {
                        eprintln!(
                            "gal pipeline: no effective executor route for role {}",
                            phase.role()
                        );
                        return EntryRoute::Exit(PhaseExit::failure(
                            ExitCode::Usage,
                            PhaseFailure::Refused,
                        ));
                    };
                    request.executor = Some(effective.executor.clone());
                }
                one_shot_route =
                    match dispatch::routing::resolve_one_shot_route(&request, &routing, None) {
                        Ok(dispatch::cli::ResolvedOneShotRoute::Routed(binding)) => Some(binding),
                        Ok(dispatch::cli::ResolvedOneShotRoute::Host(_)) => unreachable!(),
                        Err(error) => {
                            eprintln!("gal pipeline: {error}");
                            return EntryRoute::Exit(PhaseExit::failure(
                                ExitCode::Usage,
                                PhaseFailure::Refused,
                            ));
                        }
                    };
            }
        }
    }
    if host_route_request.is_some() && args.iter().any(|arg| arg == "--require-codex-stop-v1") {
        eprintln!(
            "gal pipeline: guarded host routing must be selected through the existing host attempt path"
        );
        return EntryRoute::Exit(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }
    if args.iter().any(|arg| arg == "--require-codex-stop-v1") {
        if requests_finalize_review(&args) {
            eprintln!(
                "gal pipeline: --phase finalize-review does not run under the guarded task driver; use the low-level phase path"
            );
            return EntryRoute::Exit(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        return EntryRoute::Guarded {
            args,
            one_shot_route,
        };
    }
    EntryRoute::Phase {
        args,
        one_shot_route,
        host_route_request,
    }
}

pub(super) fn pipeline_inner_body(
    args: &[String],
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
    regression_driver: Option<&mut RegressionDriver>,
) -> PhaseExit {
    match route_pipeline_entry(args, repair.is_some(), one_shot_route, custody.is_some()) {
        EntryRoute::Exit(exit) => exit,
        EntryRoute::Guarded { .. } => {
            eprintln!(
                "gal pipeline: the guarded task driver is not reachable from the dispatch phase path"
            );
            PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused)
        }
        EntryRoute::Phase {
            args,
            one_shot_route,
            host_route_request,
        } => pipeline_phase_body(
            args,
            repair,
            one_shot_route,
            host_route_request,
            custody,
            regression_driver,
        ),
    }
}

pub(super) fn pipeline_phase_body(
    args: Vec<String>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    host_route_request: Option<dispatch::cli::OneShotRouteRequest>,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
    regression_driver: Option<&mut RegressionDriver>,
) -> PhaseExit {
    match run_pipeline_phase(
        args,
        repair,
        one_shot_route,
        host_route_request,
        custody,
        regression_driver,
    ) {
        Ok(exit) | Err(exit) => exit,
    }
}

fn run_pipeline_phase(
    args: Vec<String>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    host_route_request: Option<dispatch::cli::OneShotRouteRequest>,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
    mut regression_driver: Option<&mut RegressionDriver>,
) -> Result<PhaseExit, PhaseExit> {
    let mut flags = parse_phase_flags(&args)?;
    inherit_pinned_host_dispatch(
        &args,
        &mut flags,
        one_shot_route.is_some(),
        host_route_request.is_some(),
    );
    check_phase_flags(
        &flags,
        one_shot_route.is_some(),
        host_route_request.is_some(),
    )?;
    let paths = resolve_phase_paths(&args, &flags)?;
    if flags.phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
        return Err(run_finalize_review_phase(
            &flags,
            &paths,
            one_shot_route,
            custody,
        ));
    }
    check_fix_mode(&flags, &paths)?;
    let owned_custody = acquire_phase_custody(&flags, &paths, custody)?;
    let custody = custody.or(owned_custody.as_ref());
    let mut prompt_lease = PipelinePromptLease(None);
    let attempt_token = phase_attempt_token();

    if let Some(attempt_id) = flags.abandon_attempt.as_deref() {
        return Err(run_host_abandon(&flags, &paths, attempt_id, custody));
    }

    let mut assembled = assemble_phase_spec(&flags, &paths, &attempt_token, &mut prompt_lease)?;
    let run = PhaseRun {
        flags: &flags,
        paths: &paths,
        custody,
        attempt_token: &attempt_token,
        one_shot_route: one_shot_route.as_ref(),
        owns_custody: owned_custody.is_some(),
    };
    run_test_entry(
        &run,
        &mut assembled,
        &mut prompt_lease,
        &mut regression_driver,
    )?;
    refuse_audit_entry(&run, &assembled)?;
    check_agent_contract(&run, &assembled)?;
    claim_fix_replay(&run, &assembled, &mut regression_driver)?;
    let (mut args, prompt_snapshot) = build_dispatch_args(&run, &mut assembled)?;
    let recovery = admit_recovery(&run, &mut assembled, &args, &mut prompt_lease)?;
    let phase_capture = prepare_phase_capture(&run, &assembled, &args)?;
    run_host_entry(
        &run,
        &assembled,
        &mut args,
        &prompt_snapshot,
        repair,
        &mut regression_driver,
        host_route_request,
    )?;
    let launched = launch_dispatch(
        &run,
        &assembled,
        DispatchInputs {
            args,
            prompt_snapshot,
            recovery,
            phase_capture,
        },
        &mut prompt_lease,
        &mut regression_driver,
    )?;
    check_host_open_result(&run, &launched)?;
    check_phase_evidence(&run, &assembled, &launched)?;
    retain_unconfirmed_lease(&mut prompt_lease, &launched);
    guard_fix_round(&run, &assembled, &launched)?;
    log_dispatch_outcome(&run, &launched);
    log_prompt_mutation(&run, &assembled, &launched);
    let placement = write_back_receipt(&run, &assembled, &launched, repair, &mut prompt_lease)?;
    release_phase_lease(&mut prompt_lease, &launched)?;
    publish_recovery_placement(&launched, placement)?;
    Ok(dispatch_exit(launched))
}
