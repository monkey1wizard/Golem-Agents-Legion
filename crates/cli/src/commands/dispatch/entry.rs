use super::*;

pub(crate) fn cmd_dispatch(args: &[String]) -> ExitCode {
    // In-process via the dispatch library — self-contained, no separate
    // `gal-dispatch` executable (which is not in the end-user release artifact).
    // The task spec is read from stdin, matching the gal-dispatch contract.
    let flags: Vec<String> = args.iter().skip(1).cloned().collect();
    if flags.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "gal dispatch --phase <implement|test|audit|investigate> --task <T-NN> [--workdir <p>] [--timeout <s>] [--routing <p>] [--receipt <p>]"
        );
        println!("(pipe the task spec to stdin)");
        return ExitCode::Success;
    }
    let args = match dispatch::cli::parse_args(&flags) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gal dispatch: {e}");
            return ExitCode::Usage;
        }
    };
    if !matches!(
        args.phase.as_str(),
        "implement" | "test" | "audit" | "investigate"
    ) {
        eprintln!(
            "gal dispatch: unknown phase '{}'; expected one of implement, test, audit",
            args.phase.as_str()
        );
        return ExitCode::Usage;
    }
    let mut spec = String::new();
    use std::io::Read as _;
    if let Err(e) = std::io::stdin().read_to_string(&mut spec) {
        eprintln!("gal dispatch: failed to read spec from stdin: {e}");
        return ExitCode::Usage;
    }
    let attempt_token = new_attempt_token();
    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token.clone()),
        ..AttemptContext::default()
    };
    let (outcome, route, selected) = run_expected_dispatch(
        &args,
        &spec,
        Some(&attempt_context),
        None,
        &attempt_token,
        None,
    );
    capture_dispatch_usage(
        &args,
        Some(&attempt_context),
        route.as_ref(),
        None,
        &attempt_token,
        &outcome,
        selected.as_ref(),
    );
    match outcome.exit_code {
        0 => ExitCode::Success,
        1 => ExitCode::Error,
        2 => ExitCode::NotWired,
        _ => ExitCode::Error,
    }
}

/// Ensures a research receipt at `receipt_path` carries the mandatory `mode` and
/// `winning_rule` fields after dispatch, merging into whatever a spawned executor
/// wrote (or writing a fresh minimal receipt if the file is absent) rather than
/// clobbering existing content. Idempotent: a no-op when both fields already appear.
/// Exists because `run_dispatch`'s own freshness precondition deletes a pre-written
/// skeleton receipt before spawning a routed, available executor, so a pre-dispatch
/// write alone cannot guarantee these fields land in the final file.
pub(super) fn ensure_research_receipt_mandatory_fields(
    receipt_path: &str,
    task_id: &str,
    slug: &str,
    mode: &str,
    winning_rule: &str,
) {
    let final_content = std::fs::read_to_string(receipt_path).unwrap_or_default();
    // Line-anchored, not a bare substring scan: an executor's free-form output
    // could otherwise contain an unrelated line ending in e.g. "..._mode:" and
    // falsely satisfy a substring check, skipping the mandatory-field append.
    let has_field = |field: &str| {
        final_content
            .lines()
            .any(|line| line.trim_start().starts_with(field))
    };
    if has_field("mode:") && has_field("winning_rule:") {
        return;
    }
    let mandatory_fields = format!("\nmode: {mode}\nwinning_rule: {winning_rule}\n");
    let merged = if final_content.is_empty() {
        format!("# Research Dispatch Receipt\n\ntask: {task_id}\nslug: {slug}\n{mandatory_fields}")
    } else {
        format!("{final_content}{mandatory_fields}")
    };
    if let Some(parent) = PathBuf::from(receipt_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(receipt_path, merged);
}

/// `gal research <slug> --worker <1|2>` — the dedicated research dispatch lane
/// entry point (`research` is already a registered `CommandKind`; this wires it).
/// Builds a minimal `investigate` task spec via the existing
/// `pipeline::task_spec::assemble_task_spec` machinery (executor-smoke
/// precedent, `crates/cli/src/commands/executor_smoke.rs:220`) and dispatches
/// it in-process via the existing `dispatch::run::run_dispatch` internals,
/// scoping its receipt/executor-log directory under the `.dev/research/<slug>.md`
/// scope already wired for `gal pipeline` (`resolve_receipt_path` /
/// `resolve_log_dir_override`). The dispatched task id is `worker-<n>`.
///
/// Worker `#0` is always a native subagent, never dispatched — rejected here
/// with that explanation rather than silently falling through to a lookup.
/// Any worker other than `1`/`2` is rejected as out of range.
pub(crate) fn cmd_research(args: &[String]) -> ExitCode {
    let flags: Vec<String> = args.iter().skip(1).cloned().collect();
    if flags.iter().any(|a| a == "--help" || a == "-h") {
        println!("gal research <slug> --worker <1|2>");
        return ExitCode::Success;
    }

    let Some(slug) = flags.first().filter(|s| !s.starts_with('-')) else {
        eprintln!("gal research: missing <slug>");
        eprintln!("usage: gal research <slug> --worker <1|2>");
        return ExitCode::Usage;
    };
    let slug = slug.clone();

    let mut worker: Option<u32> = None;
    let mut index = 1usize;
    while index < flags.len() {
        match flags[index].as_str() {
            "--worker" => {
                index += 1;
                let Some(value) = flags.get(index) else {
                    eprintln!("gal research: --worker requires a value");
                    return ExitCode::Usage;
                };
                worker = match value.parse::<u32>() {
                    Ok(v) => Some(v),
                    Err(_) => {
                        eprintln!(
                            "gal research: invalid --worker value '{value}'; expected 1 or 2"
                        );
                        return ExitCode::Usage;
                    }
                };
            }
            other => {
                eprintln!("gal research: unknown argument '{other}'");
                return ExitCode::Usage;
            }
        }
        index += 1;
    }

    let Some(worker) = worker else {
        eprintln!("gal research: --worker is required (1 or 2)");
        return ExitCode::Usage;
    };
    if worker == 0 {
        eprintln!(
            "gal research: --worker 0 cannot be dispatched; worker #0 is always a native \
             subagent, never dispatched"
        );
        return ExitCode::Usage;
    }
    if worker > 2 {
        eprintln!("gal research: --worker {worker} out of range; expected 1 or 2");
        return ExitCode::Usage;
    }

    let workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let research_path = PathBuf::from(".dev")
        .join("research")
        .join(format!("{slug}.md"));
    let research_path_disp = research_path.to_string_lossy().replace('\\', "/");
    let task_id = format!("worker-{worker}");

    let receipt = match resolve_receipt_path(
        Some(&research_path),
        Some(&format!("worker-{worker}")),
        format!("investigate-{worker}.receipt.md"),
    ) {
        Ok(path) => path.to_string_lossy().replace('\\', "/"),
        Err(error) => {
            eprintln!("gal research: {error}");
            return ExitCode::Error;
        }
    };

    // Resolve the winning routing rule (`resolve_worker_route`) up front so
    // the receipt can name it, and derive the execution mode from whether that
    // rule produced a dispatch target: `routed` when it did, `subagent` when the
    // resolution fell back to a native subagent. Mode is mandatory on this
    // receipt so a subagent run is never mistaken for a routed run.
    let routing_table = dispatch::routing::load_routing_default();
    let worker_route = dispatch::routing::resolve_worker_route(worker, &routing_table);
    let mode = if worker_route.route.is_some() {
        "routed"
    } else {
        "subagent"
    };

    if let Some(parent) = PathBuf::from(&receipt).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let receipt_skeleton = format!(
        "# Research Dispatch Receipt\n\n\
         task: {task_id}\n\
         slug: {slug}\n\
         mode: {mode}\n\
         winning_rule: {winning_rule}\n\
         status: dispatched\n",
        winning_rule = worker_route.winning_rule,
    );
    let _ = std::fs::write(&receipt, receipt_skeleton);

    let now = gal_foundation::time::now_timestamp();
    let branch = git_current_branch();
    let head = git_head_short();
    let prompt_body = format!(
        "## Tasks\n\n\
         - [ ] {task_id} — Research: {slug} (dispatched worker {worker})\n\
         \x20 - Change: investigate `{slug}` and write findings to the research brief.\n"
    );
    let input = pipeline::task_spec::TaskSpecInput {
        task_scope: &task_id,
        phase: "investigate",
        prompt_path: &research_path_disp,
        prompt_body: &prompt_body,
        generated: &now,
        git_branch: &branch,
        git_head: &head,
        convention_hints: None,
        receipt_path: Some(&receipt),
        agent_contract_body: None,
        fix_mode: false,
    };
    let spec = match pipeline::task_spec::assemble_task_spec(&input) {
        Ok(spec) => spec.markdown,
        Err(e) => {
            eprintln!("gal research: task-spec assembly failed: {e}");
            return ExitCode::Error;
        }
    };

    let dispatch_args = dispatch::cli::DispatchArgs {
        phase: dispatch::stage::Phase::Investigate,
        task: task_id.clone(),
        workdir: workdir.clone(),
        receipt_path: Some(PathBuf::from(&receipt)),
        log_dir_override: match resolve_log_dir_override(
            &workdir,
            Some(&research_path),
            Some(&task_id),
        ) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("gal research: {error}");
                return ExitCode::Error;
            }
        },
        worker: Some(worker),
        ..Default::default()
    };
    if let Some(dir) = &dispatch_args.log_dir_override {
        let _ = std::fs::create_dir_all(dir);
    }

    let attempt_token = new_attempt_token();
    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token.clone()),
        ..AttemptContext::default()
    };
    let (outcome, route, selected) = run_expected_dispatch(
        &dispatch_args,
        &spec,
        Some(&attempt_context),
        Some(&research_path),
        &attempt_token,
        None,
    );
    capture_dispatch_usage(
        &dispatch_args,
        Some(&attempt_context),
        route.as_ref(),
        Some(&research_path),
        &attempt_token,
        &outcome,
        selected.as_ref(),
    );

    // The pre-dispatch skeleton write above is not the final answer for a routed,
    // available executor: `run_dispatch`'s own freshness precondition deletes any
    // pre-existing file at this managed receipt path before spawning, so the
    // executor's own completion write-back is what actually lands. That write-back
    // is not required to carry `mode`/`winning_rule` (it is free-form executor
    // output), so re-apply both mandatory fields here, after dispatch, merging into
    // whatever the executor wrote rather than clobbering it. This covers every
    // outcome: no-receipt (file absent — write the skeleton fresh), executor wrote
    // its own content without these fields (append them), or a native-subagent /
    // pre-spawn-degrade run that never disturbed the skeleton (fields already
    // present, appending a duplicate second copy is harmless — both readers this
    // repository has treat the field as present, not as unique-per-file).
    ensure_research_receipt_mandatory_fields(
        &receipt,
        &task_id,
        &slug,
        mode,
        worker_route.winning_rule,
    );

    match outcome.exit_code {
        0 => ExitCode::Success,
        1 => ExitCode::Error,
        2 => ExitCode::NotWired,
        _ => ExitCode::Error,
    }
}

/// What a `gal pipeline` invocation needs after the dispatch entry checks.
pub(in crate::commands) enum PipelineEntry {
    /// The invocation finished in dispatch.
    Done(ExitCode),
    /// The invocation asks for the guarded task driver, which the caller runs.
    Guarded(GuardedEntryRequest),
}

/// The inputs of the guarded task driver for one invocation.
pub(in crate::commands) struct GuardedEntryRequest {
    pub(in crate::commands) args: Vec<String>,
    pub(in crate::commands) repair: Option<crate::commands::format_repair::RepairInvocation>,
    pub(in crate::commands) one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
}

/// Run the dispatch side of `gal pipeline`. A guarded request is returned, not run, because
/// the guarded driver sits above dispatch.
pub(in crate::commands) fn enter_pipeline(args: &[String]) -> PipelineEntry {
    let (args, mut repair) =
        match crate::commands::format_repair::RepairInvocation::parse_optional(args) {
            Ok(parsed) => parsed,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PipelineEntry::Done(ExitCode::Usage);
            }
        };
    match route_pipeline_entry(&args, repair.is_some(), None, false) {
        EntryRoute::Exit(exit) => PipelineEntry::Done(exit.code()),
        EntryRoute::Guarded {
            args,
            one_shot_route,
        } => PipelineEntry::Guarded(GuardedEntryRequest {
            args,
            repair,
            one_shot_route,
        }),
        EntryRoute::Phase {
            args,
            one_shot_route,
            host_route_request,
        } => PipelineEntry::Done(
            pipeline_phase_body(
                args,
                &mut repair,
                one_shot_route,
                host_route_request,
                None,
                None,
            )
            .code(),
        ),
    }
}

/// Test-only runner of the dispatch path. A guarded request ends in an error exit.
#[cfg(test)]
pub(crate) fn cmd_pipeline_unguarded(args: &[String]) -> ExitCode {
    let (args, mut repair) =
        match crate::commands::format_repair::RepairInvocation::parse_optional(args) {
            Ok(parsed) => parsed,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return ExitCode::Usage;
            }
        };
    cmd_pipeline_inner(&args, &mut repair)
}

#[cfg(test)]
pub(crate) fn cmd_pipeline_inner(
    args: &[String],
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
) -> ExitCode {
    cmd_pipeline_inner_with_binding(args, repair, None, None, None)
}

pub(super) fn acquire_pipeline_entry_custody(
    workdir: &Path,
    input: &Path,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
) -> Result<Option<crate::commands::run_state::custody::OperationCustody>, String> {
    if custody.is_some() || resolve_pipeline_input(input) == PipelineInput::RawSpec {
        return Ok(None);
    }
    let scope = resolve_scope(input)?;
    crate::commands::run_state::custody::OperationCustody::acquire(workdir, &scope).map(Some)
}

pub(in crate::commands) fn cmd_pipeline_inner_with_binding(
    args: &[String],
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
    mut regression_driver: Option<&mut RegressionDriver>,
) -> ExitCode {
    let exit = pipeline_inner_body(
        args,
        repair,
        one_shot_route,
        custody,
        regression_driver.as_deref_mut(),
    );
    let code = exit.code();
    if let Some(driver) = regression_driver {
        driver.failure = exit.failure;
        if let Err(error) = driver.finish_fix_operation(code == ExitCode::Success) {
            eprintln!("gal pipeline: fix operation record failed: {error}");
            return ExitCode::Error;
        }
    }
    code
}
