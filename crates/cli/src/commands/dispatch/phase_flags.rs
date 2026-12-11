//! The flag and path steps at the head of a dispatch phase run.

use super::*;
use pipeline::phase_failure::PhaseFailure;

/// The options of a `gal pipeline` invocation after the routing checks.
#[derive(Clone)]
pub(super) struct PhaseFlags {
    pub(super) phase: String,
    pub(super) task_override: Option<String>,
    pub(super) receipt_path: Option<String>,
    pub(super) workdir_flag: Option<String>,
    pub(super) fix_mode: bool,
    pub(super) host_dispatch: bool,
    pub(super) close_attempt: Option<String>,
    pub(super) abandon_attempt: Option<String>,
    pub(super) recover_missing_leases: bool,
    pub(super) host_session: Option<String>,
    pub(super) tier_override: Option<dispatch::model_tier::ModelTier>,
    pub(super) tier_reason: Option<String>,
}

/// The working directory and the input of a phase run, resolved from the flags.
#[derive(Clone)]
pub(super) struct PhasePaths {
    pub(super) workdir: PathBuf,
    pub(super) raw_workdir: PathBuf,
    pub(super) input_path: PathBuf,
    pub(super) raw_input_path: PathBuf,
    pub(super) input_kind: PipelineInput,
}

/// The values every step after the flag checks reads.
pub(super) struct PhaseRun<'a> {
    pub(super) flags: &'a PhaseFlags,
    pub(super) paths: &'a PhasePaths,
    pub(super) custody: Option<&'a crate::commands::run_state::custody::OperationCustody>,
    pub(super) attempt_token: &'a str,
    pub(super) one_shot_route: Option<&'a dispatch::cli::RoutedRouteBinding>,
    pub(super) owns_custody: bool,
}

/// Read the options that follow the input path. An invocation without an input path or with an
/// unknown option ends here.
pub(super) fn parse_phase_flags(args: &[String]) -> Result<PhaseFlags, PhaseExit> {
    if args.len() < 2 {
        eprintln!("gal pipeline: missing plan / prompt / task-spec path");
        eprintln!(
            "usage: gal pipeline <PromptPath|SourcePlanPath|TaskSpecPath> [--phase <phase>] [--task <T-NN>] [--receipt <path>] [--fix]"
        );
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }

    let mut phase = String::from("implement");
    let mut task_override: Option<String> = None;
    let mut receipt_path: Option<String> = None;
    let mut workdir_flag: Option<String> = None;
    let mut fix_mode = false;
    let mut host_dispatch = false;
    let mut close_attempt: Option<String> = None;
    let mut abandon_attempt: Option<String> = None;
    let mut recover_missing_leases = false;
    let mut host_session: Option<String> = None;
    let mut tier_override: Option<dispatch::model_tier::ModelTier> = None;
    let mut tier_reason: Option<String> = None;

    let mut index = 2usize;
    while index < args.len() {
        match args[index].as_str() {
            "--phase" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --phase requires a value");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                phase = value.clone();
            }
            "--task" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --task requires a value");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                task_override = Some(value.clone());
            }
            "--receipt" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --receipt requires a value");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                receipt_path = Some(value.clone());
            }
            "--workdir" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --workdir requires a value");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                workdir_flag = Some(value.clone());
            }
            "--fix" => fix_mode = true,
            "--dispatch" => {
                index += 1;
                if args.get(index).is_none_or(|value| value != "host-subagent") {
                    eprintln!("gal pipeline: --dispatch requires host-subagent");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                }
                host_dispatch = true;
            }
            "--close" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --close requires an attempt id");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                close_attempt = Some(value.clone());
            }
            "--abandon" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --abandon requires an attempt id");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                abandon_attempt = Some(value.clone());
            }
            "--recover-missing-leases" => recover_missing_leases = true,
            "--session" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --session requires a value");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                host_session = Some(value.clone());
            }
            "--tier" => {
                index += 1;
                tier_override = match args.get(index).map(String::as_str) {
                    Some("light") => Some(dispatch::model_tier::ModelTier::Light),
                    Some("standard") => Some(dispatch::model_tier::ModelTier::Standard),
                    Some("deep") => Some(dispatch::model_tier::ModelTier::Deep),
                    _ => {
                        eprintln!("gal pipeline: --tier requires light, standard, or deep");
                        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                    }
                };
            }
            "--tier-reason" => {
                index += 1;
                let Some(value) = args.get(index).filter(|v| !v.trim().is_empty()) else {
                    eprintln!("gal pipeline: --tier-reason requires a non-empty value");
                    return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
                };
                tier_reason = Some(value.clone());
            }
            "--host" => {
                eprintln!(
                    "gal pipeline: unknown argument '--host'; the host comes from the preflight pin"
                );
                return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
            }
            other => {
                eprintln!("gal pipeline: unknown argument '{other}'");
                return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
            }
        }
        index += 1;
    }

    Ok(PhaseFlags {
        phase,
        task_override,
        receipt_path,
        workdir_flag,
        fix_mode,
        host_dispatch,
        close_attempt,
        abandon_attempt,
        recover_missing_leases,
        host_session,
        tier_override,
        tier_reason,
    })
}

/// A phase that opens an attempt follows a host-subagent preflight pin when the call gives no
/// dispatch option. The call then behaves as if it had `--dispatch host-subagent`, so it never
/// falls back to a text dispatch. Every other call keeps its flags: a close, an abandon, a
/// recovery, a finalize review, a one-shot route, a routed pin, and a missing or unreadable pin.
pub(super) fn inherit_pinned_host_dispatch(
    args: &[String],
    flags: &mut PhaseFlags,
    one_shot_route_present: bool,
    host_route_request_present: bool,
) {
    if flags.host_dispatch
        || flags.close_attempt.is_some()
        || flags.abandon_attempt.is_some()
        || flags.recover_missing_leases
        || flags.host_session.is_some()
        || one_shot_route_present
        || host_route_request_present
        || flags.phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE)
        || args.len() < 2
    {
        return;
    }
    let workdir = flags
        .workdir_flag
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let raw_input = PathBuf::from(&args[1]);
    let input = if raw_input.is_absolute() {
        raw_input
    } else {
        workdir.join(raw_input)
    };
    let canonical = |path: &Path| {
        std::fs::canonicalize(path).ok().map(|path| {
            PathBuf::from(crate::commands::pipeline_execution::binding_path_text(
                &path,
            ))
        })
    };
    let (Some(workdir), Some(input)) = (canonical(&workdir), canonical(&input)) else {
        return;
    };
    if resolve_pipeline_input(&input) != PipelineInput::Prompt {
        return;
    }
    let Ok(pin) = read_preflight_pin(&workdir, &input) else {
        return;
    };
    if pin.dispatch_mode != pipeline::preflight_pin::DispatchMode::HostSubagent {
        return;
    }
    eprintln!(
        "dispatch=host-subagent source=preflight-pin host={}",
        pin.host.as_deref().unwrap_or("none")
    );
    flags.host_dispatch = true;
}

/// Refuse option combinations that no phase run accepts.
pub(super) fn check_phase_flags(
    flags: &PhaseFlags,
    one_shot_route_present: bool,
    host_route_request_present: bool,
) -> Result<(), PhaseExit> {
    let phase = &flags.phase;
    let receipt_path = &flags.receipt_path;
    let fix_mode = flags.fix_mode;
    let host_dispatch = flags.host_dispatch;
    let close_attempt = &flags.close_attempt;
    let abandon_attempt = &flags.abandon_attempt;
    let recover_missing_leases = flags.recover_missing_leases;
    let host_session = &flags.host_session;
    let tier_override = &flags.tier_override;
    let tier_reason = &flags.tier_reason;

    if phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE)
        && (tier_override.is_some() || tier_reason.is_some())
    {
        eprintln!("gal pipeline: --tier and --tier-reason do not apply to --phase finalize-review; the tier of a finalize review is fixed by the phase");
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }
    if (close_attempt.is_some() != host_session.is_some())
        || (close_attempt.is_some()
            && (host_dispatch || tier_override.is_some() || tier_reason.is_some()))
        || (abandon_attempt.is_some()
            && (close_attempt.is_some()
                || host_session.is_some()
                || host_dispatch
                || tier_override.is_some()
                || tier_reason.is_some()))
        || (tier_override.is_some() != tier_reason.is_some())
    {
        eprintln!(
            "gal pipeline: --close and --session must be paired; tier options apply only to open"
        );
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }
    if (close_attempt.is_some() || abandon_attempt.is_some())
        && (one_shot_route_present || host_route_request_present)
    {
        eprintln!(
            "gal pipeline: one-shot route options apply only when opening a pipeline attempt"
        );
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }
    if (tier_override.is_some() || tier_reason.is_some()) && !host_dispatch {
        eprintln!("gal pipeline: tier options require --dispatch host-subagent");
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }
    if recover_missing_leases {
        if close_attempt.is_some()
            || host_session.is_some()
            || host_dispatch
            || tier_override.is_some()
            || tier_reason.is_some()
        {
            eprintln!(
                "gal pipeline: --recover-missing-leases cannot be combined with --close, --session, --dispatch, or tier options"
            );
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        if one_shot_route_present || host_route_request_present {
            eprintln!(
                "gal pipeline: --recover-missing-leases cannot be combined with one-shot route options"
            );
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        if fix_mode {
            eprintln!("gal pipeline: --recover-missing-leases cannot be combined with --fix");
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        if receipt_path.is_some() {
            eprintln!("gal pipeline: --recover-missing-leases cannot be combined with --receipt");
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        if phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
            eprintln!(
                "gal pipeline: --recover-missing-leases does not apply to --phase finalize-review"
            );
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
        if abandon_attempt.is_none() {
            eprintln!("gal pipeline: --recover-missing-leases requires --abandon");
            return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
        }
    }

    if let Err(message) = validate_pipeline_phase(phase) {
        eprintln!("gal pipeline: {message}");
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }

    Ok(())
}

/// Resolve the working directory and the input path. A host attempt uses canonical paths.
pub(super) fn resolve_phase_paths(
    args: &[String],
    flags: &PhaseFlags,
) -> Result<PhasePaths, PhaseExit> {
    let raw_input = PathBuf::from(&args[1]);
    let workdir_flag = flags.workdir_flag.clone();
    let host_dispatch = flags.host_dispatch;
    let close_attempt = &flags.close_attempt;
    let abandon_attempt = &flags.abandon_attempt;
    let recover_missing_leases = flags.recover_missing_leases;

    let workdir = workdir_flag
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let raw_workdir = workdir.clone();
    let input_path = if raw_input.is_absolute() {
        raw_input
    } else {
        workdir.join(&raw_input)
    };
    let raw_input_path = input_path.clone();
    let workdir = if host_dispatch || close_attempt.is_some() || abandon_attempt.is_some() {
        match std::fs::canonicalize(&workdir) {
            Ok(path) => PathBuf::from(crate::commands::pipeline_execution::binding_path_text(
                &path,
            )),
            Err(error) => {
                eprintln!("gal pipeline: host worktree unavailable: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
    } else {
        workdir
    };
    let input_path = if host_dispatch || close_attempt.is_some() || abandon_attempt.is_some() {
        match std::fs::canonicalize(&input_path) {
            Ok(path) => PathBuf::from(crate::commands::pipeline_execution::binding_path_text(
                &path,
            )),
            Err(error) => {
                eprintln!("gal pipeline: host prompt unavailable: {error}");
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
        }
    } else {
        input_path
    };
    let input_kind = resolve_pipeline_input(&input_path);
    if recover_missing_leases && input_kind == PipelineInput::RawSpec {
        eprintln!("gal pipeline: --recover-missing-leases requires a plan-scoped prompt");
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }

    Ok(PhasePaths {
        workdir,
        raw_workdir,
        input_path,
        raw_input_path,
        input_kind,
    })
}

/// Run the finalize review phase. It has its own entry and ends the run.
pub(super) fn run_finalize_review_phase(
    flags: &PhaseFlags,
    paths: &PhasePaths,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
) -> PhaseExit {
    pre_dispatch_exit(run_finalize_review(&FinalizeReviewRequest {
        input_path: &paths.input_path,
        input_kind: paths.input_kind,
        workdir: &paths.workdir,
        task_override: flags.task_override.as_deref(),
        receipt_override: flags.receipt_path.as_deref(),
        fix_mode: flags.fix_mode,
        host_dispatch: flags.host_dispatch,
        close_attempt: flags.close_attempt.as_deref(),
        abandon_attempt: flags.abandon_attempt.as_deref(),
        host_session: flags.host_session.as_deref(),
        one_shot_route,
        custody,
    }))
}

/// Refuse `--fix` for a phase or input that does not support it.
pub(super) fn check_fix_mode(flags: &PhaseFlags, paths: &PhasePaths) -> Result<(), PhaseExit> {
    if let Err(message) = validate_fix_mode(flags.fix_mode, &flags.phase, paths.input_kind) {
        eprintln!("gal pipeline: {message}");
        return Err(PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused));
    }
    Ok(())
}

/// Take the operation custody of a plan entry unless the caller already holds it or the run only
/// recovers missing leases.
pub(super) fn acquire_phase_custody(
    flags: &PhaseFlags,
    paths: &PhasePaths,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
) -> Result<Option<crate::commands::run_state::custody::OperationCustody>, PhaseExit> {
    if flags.recover_missing_leases {
        return Ok(None);
    }
    match acquire_pipeline_entry_custody(&paths.workdir, &paths.input_path, custody) {
        Ok(token) => Ok(token),
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused))
        }
    }
}

/// The token that names this attempt: the process id and the clock.
pub(super) fn phase_attempt_token() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
