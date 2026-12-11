use super::*;
use pipeline::phase_failure::PhaseFailure;

pub(super) fn run_abandon_routed(
    args: &[String],
    has_repair: bool,
    has_route: bool,
    has_custody: bool,
) -> PhaseExit {
    if has_repair {
        eprintln!("gal pipeline: --abandon-routed cannot be combined with --format-repair-context");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if has_route {
        eprintln!("gal pipeline: --abandon-routed cannot be combined with route options");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if has_custody {
        eprintln!("gal pipeline: --abandon-routed cannot run under inherited operation custody");
        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
    }
    if args.len() < 2 || args[1].starts_with('-') {
        eprintln!("gal pipeline: --abandon-routed requires a plan-scoped prompt path");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    let raw_input = PathBuf::from(&args[1]);
    let mut phase: Option<String> = None;
    let mut task: Option<String> = None;
    let mut token: Option<String> = None;
    let mut workdir_flag: Option<String> = None;
    let mut index = 2usize;
    while index < args.len() {
        match args[index].as_str() {
            "--phase" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --phase requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                phase = Some(value.clone());
            }
            "--task" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --task requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                task = Some(value.clone());
            }
            "--abandon-routed" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --abandon-routed requires a token");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                if token.is_some() {
                    eprintln!("gal pipeline: duplicate --abandon-routed");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                }
                token = Some(value.clone());
            }
            "--workdir" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --workdir requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                workdir_flag = Some(value.clone());
            }
            other => {
                eprintln!("gal pipeline: --abandon-routed cannot be combined with '{other}'");
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        }
        index += 1;
    }
    let (Some(phase), Some(task), Some(token)) = (phase, task, token) else {
        eprintln!(
            "gal pipeline: --abandon-routed requires --phase <phase>, --task <T-NN>, and a token"
        );
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    };
    if phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
        eprintln!("gal pipeline: --abandon-routed does not apply to --phase finalize-review");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if let Err(message) = validate_pipeline_phase(&phase) {
        eprintln!("gal pipeline: {message}");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if task.trim().is_empty() || task.contains(['/', '\\']) || task.starts_with('.') {
        eprintln!("gal pipeline: --abandon-routed requires a valid --task id");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    let workdir = workdir_flag
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let input_path = if raw_input.is_absolute() {
        raw_input
    } else {
        workdir.join(&raw_input)
    };
    let workdir = match std::fs::canonicalize(&workdir) {
        Ok(path) => PathBuf::from(crate::commands::pipeline_execution::binding_path_text(
            &path,
        )),
        Err(error) => {
            eprintln!("gal pipeline: worktree unavailable: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    let input_path = match std::fs::canonicalize(&input_path) {
        Ok(path) => PathBuf::from(crate::commands::pipeline_execution::binding_path_text(
            &path,
        )),
        Err(error) => {
            eprintln!("gal pipeline: prompt unavailable: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    if resolve_pipeline_input(&input_path) != PipelineInput::Prompt {
        eprintln!("gal pipeline: --abandon-routed requires a plan-scoped prompt");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    let scope = match resolve_scope(&input_path) {
        Ok(scope) => scope,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    let plan = match dispatch::run::plan_routed_abandon_or_custody_only(
        &workdir,
        &input_path,
        &scope,
        &task,
        &phase,
        &token,
    ) {
        Ok(plan) => plan,
        Err(dispatch::run::RoutedAbandonError::InvalidToken(bad)) => {
            eprintln!("gal pipeline: invalid routed attempt token '{bad}'; expected <pid>-<nanos>");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    // Order: inspect custody (lock held, nothing changed) -> write the planned
    // audit -> reclaim custody -> remove leases and rewrite the log -> mark the
    // audit completed. A failing step leaves every later item untouched.
    let inspection = match crate::commands::run_state::custody::OperationCustody::inspect_stale(
        &workdir, &scope,
    ) {
        Ok(inspection) => inspection,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    // A token with no log and no lease is recovered only when the custody names its dead owner.
    if plan.is_custody_only() && !custody_owner_is_pid(inspection.previous_owner(), plan.pid) {
        eprintln!("gal pipeline: {}", plan.no_artifact_error());
        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
    }
    let audit_path =
        match dispatch::run::write_routed_abandon_audit(&plan, inspection.previous_owner()) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        };
    let _custody = match inspection.reclaim() {
        Ok(custody) => custody,
        Err(error) => {
            eprintln!(
                "gal pipeline: {error}; planned audit left at '{}'",
                audit_path.display()
            );
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    if let Err(error) = dispatch::run::execute_routed_abandon(&plan, &audit_path) {
        eprintln!("gal pipeline: {error}");
        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
    }
    if let Some(other_token) = &plan.other_prompt_lease_owner {
        eprintln!(
            "gal pipeline: prompt writer lease held by another token '{other_token}'; recover with: gal pipeline {} --phase <phase> --task <T-NN> --abandon-routed {other_token}",
            input_path.display()
        );
    }
    PhaseExit::success(ExitCode::Success)
}

/// Whether a custody `owner` record names `pid`.
fn custody_owner_is_pid(owner: Option<&str>, pid: u32) -> bool {
    owner.is_some_and(|text| {
        text.lines()
            .any(|line| line.strip_prefix("pid=") == Some(pid.to_string().as_str()))
    })
}
