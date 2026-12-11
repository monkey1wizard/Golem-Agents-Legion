use super::*;

/// Opens the operation for a run that continues after a terminal stop. Callers invoke it after
/// their refusal checks and before their coordinator writes. Resume opens it through its own
/// preflight.
pub(super) fn open_resumed_operation(
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), String> {
    observation.as_mut().map_or(Ok(()), |observation| {
        observation.resume_pipeline_operation().map_err(|error| {
            format!("pipeline operation unavailable after a terminal stop: {error}")
        })
    })
}

pub(super) fn continuation(
    args: &EntryArgs,
    root: &Path,
    custody: Option<&OperationCustody>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
    recovered_regressions: bool,
    fix_successor: Option<&test_engine::operation_record::RecoverySuccessor>,
) -> Option<ExitCode> {
    if args.action == ContinuationAction::Entry {
        return None;
    }
    let path = root.join("coordinator.json");
    let mut state: CoordinatorState = match read_bounded(&path)
        .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
    {
        Ok(value) => value,
        Err(error) => return Some(fail(format!("coordinator unavailable: {error}"))),
    };
    if state.profile != ContinuationProfile::CodexStopV1
        || state.plan_scope
            != root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
    {
        return Some(fail("coordinator does not match guarded plan root"));
    }
    match args.action {
        ContinuationAction::Status => {
            println!("{}", state.bounded_status());
            Some(ExitCode::Success)
        }
        ContinuationAction::SubmitCheckpointReceipt => Some(submit_checkpoint_receipt(
            root,
            &path,
            &mut state,
            custody,
            observation,
        )),
        ContinuationAction::RecoverOperation => {
            recover_operation(args, root, &path, &state, custody, repair, observation)
        }
        ContinuationAction::ResumeHost => Some(
            match resume_host(root, args.host_resume.clone().unwrap(), repair, observation) {
                Ok(()) => ExitCode::Success,
                Err(error) => fail(error),
            },
        ),
        ContinuationAction::Resume => Some(resume(
            args,
            root,
            &path,
            &mut state,
            custody,
            repair,
            observation,
            recovered_regressions,
            fix_successor,
        )),
        ContinuationAction::Entry => None,
    }
}

fn resume_refusals(
    args: &EntryArgs,
    root: &Path,
    state: &CoordinatorState,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), ExitCode> {
    if resume_phase_handler(&args.phase).is_none() {
        if let Some(observation) = observation.as_mut() {
            observation.invariant("inv-allowed-edge", false);
        }
        return Err(fail(format!(
            "unhandled guarded resume phase '{}'",
            args.phase
        )));
    }
    if let Some(observation) = observation.as_mut() {
        observation.invariant("inv-single-custody", state.active_attempt.is_none());
    }
    if state.active_attempt.is_some() {
        return Err(fail("active attempt exists; refusing provider start"));
    }
    if state
        .checkpoint
        .as_ref()
        .is_some_and(|checkpoint| checkpoint.consumed_receipt_id.is_none())
    {
        if let Some(observation) = observation.as_mut() {
            observation.invariant("inv-allowed-edge", false);
        }
        return Err(fail("unconsumed checkpoint exists; refusing resume"));
    }
    let journal = root.join("projection-journal.json");
    if journal.exists() && crate::commands::report_capture::recover_run_journal(&journal).is_err() {
        return Err(fail("pending projection journal recovery failed"));
    }
    Ok(())
}

fn resume_entry_latch(
    args: &EntryArgs,
    root: &Path,
    state: &CoordinatorState,
    observation: &Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(PathBuf, bool), ExitCode> {
    let prompt = pipeline::support::worktree_root::current_worktree_root()
        .ok()
        .map(|cwd| {
            cwd.join(".dev/plans")
                .join(format!("{}.prompt.md", state.plan_scope))
        });
    let prompt = match prompt.and_then(|p| fs::canonicalize(p).ok()) {
        Some(p) => p,
        None => return Err(fail("resume entry-latch prompt unavailable")),
    };
    let segment = digest(
        format!(
            "resume:{}:{}",
            state.revision,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
        .as_bytes(),
    );
    let receipt_path = root.join(format!("resume-preflight-{segment}.receipt.md"));
    let preflight = crate::commands::pipeline_preflight::cmd_pipeline_preflight_observed(
        &[
            "pipeline-preflight".into(),
            prompt.to_string_lossy().into_owned(),
            "--receipt".into(),
            receipt_path.to_string_lossy().into_owned(),
        ],
        observation
            .as_ref()
            .map(|observation| observation.association()),
    );
    let receipt = fs::read_to_string(&receipt_path).unwrap_or_default();
    let entered = preflight == ExitCode::Success
        && receipt.lines().any(|line| line.trim() == "overall: pass");
    // A resumed converge whose only preflight failure is the prompt size still runs the
    // converge check, which stops the run with that reason. The receipt stays failed.
    let oversized_close =
        !entered && args.phase == "converge" && preflight_fails_only_prompt_size(&receipt);
    if !entered && !oversized_close {
        return Err(fail("resume entry latch did not pass"));
    }
    Ok((prompt, oversized_close))
}

fn record_resume_state(
    args: &EntryArgs,
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
) -> Result<(), ExitCode> {
    if let Ok(pin) = crate::commands::run_state::preflight_pin::read_pin(prompt) {
        if pin.dispatch_mode == pipeline::preflight_pin::DispatchMode::HostSubagent {
            state.pinned_mode = Some("host-subagent".into());
            state.pinned_host = pin.host;
        }
    }
    let task = args.task.as_deref().unwrap_or_default();
    state.task_id = task.to_string();
    state.phase = args.phase.clone();
    state.next_action = NextAction::ResumeTask {
        task_id: task.to_string(),
        phase: args.phase.clone(),
    };
    state.revision = state.revision.saturating_add(1);
    if let Err(error) = atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default()) {
        return Err(fail(error.to_string()));
    }
    Ok(())
}

fn resume_converge(
    args: &EntryArgs,
    root: &Path,
    path: &Path,
    state: &mut CoordinatorState,
    prompt: &Path,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
    oversized_close: bool,
) -> ExitCode {
    let task = args.task.as_deref().unwrap_or_default();
    let prompt_arg = format!(".dev/plans/{}.prompt.md", state.plan_scope);
    let converge_receipt = root.join(format!("{task}-converge.receipt.md"));
    let converge_args = vec![
        "pipeline-converge-check".into(),
        prompt_arg.clone(),
        "--task".into(),
        task.to_string(),
        "--receipt".into(),
        converge_receipt.to_string_lossy().into_owned(),
    ];
    let convergence = crate::commands::converge_check::cmd_pipeline_converge_check(&converge_args);
    if let Some(observation) = observation.as_mut() {
        observation.invariant("inv-completed-evidence", convergence == ExitCode::Success);
    }
    if convergence != ExitCode::Success {
        let oversized = fs::read_to_string(&converge_receipt).is_ok_and(|receipt| {
            receipt
                .lines()
                .any(|line| line.starts_with("| prompt-size | fail |"))
        });
        if oversized {
            state.next_action = NextAction::Blocked {
                reason: pipeline::stop_reason::PROMPT_SIZE_REASON.into(),
            };
            state.revision = state.revision.saturating_add(1);
            if let Err(error) =
                atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default())
            {
                return fail(error.to_string());
            }
        }
        println!("{}", state.bounded_status());
        return convergence;
    }
    if oversized_close {
        return fail("resume entry latch did not pass");
    }
    let boundary_receipt = root.join(format!("{task}-state-boundary.receipt.md"));
    let boundary_args = vec![
        "boundary-check".into(),
        prompt_arg,
        "--task".into(),
        task.to_string(),
        "--boundary-kind".into(),
        "state-recording".into(),
        "--receipt".into(),
        boundary_receipt.to_string_lossy().into_owned(),
    ];
    let boundary = crate::commands::boundary_check::cmd_boundary_check(&boundary_args);
    if boundary != ExitCode::Success {
        println!("{}", state.bounded_status());
        return boundary;
    }
    let prompt_text = match fs::read_to_string(prompt) {
        Ok(text) => text,
        Err(error) => {
            return fail(format!("converged prompt unavailable: {error}"));
        }
    };
    let slug = match prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
    {
        Some(slug) => slug,
        None => return fail("converged prompt has invalid name"),
    };
    let repo = match pipeline::support::worktree_root::current_worktree_root() {
        Ok(repo) => repo,
        Err(error) => {
            return fail(format!("repository path unavailable: {error}"));
        }
    };
    let source = repo.join(".dev/plans").join(format!("{slug}.md"));
    let state_surface = repo.join(".dev/state.md");
    let source_bytes = match fs::read(&source) {
        Ok(bytes) => bytes,
        Err(error) => return fail(format!("source plan unavailable: {error}")),
    };
    let state_bytes = match fs::read(&state_surface) {
        Ok(bytes) => bytes,
        Err(error) => return fail(format!("state surface unavailable: {error}")),
    };
    let prompt_bytes = prompt_text.as_bytes().to_vec();
    let remaining_tasks = pipeline::receipt::task_checkbox_projection(&prompt_text).unchecked;
    let journal = root.join("projection-journal.json");
    let projections = [
        pipeline::projection_journal::Projection {
            path: prompt.to_path_buf(),
            bytes: prompt_bytes,
        },
        pipeline::projection_journal::Projection {
            path: source,
            bytes: source_bytes,
        },
        pipeline::projection_journal::Projection {
            path: state_surface,
            bytes: state_bytes,
        },
    ];
    let applied = crate::commands::report_capture::guard_run_journal(&journal).and_then(|_held| {
        pipeline::projection_journal::apply(&journal, projections)
            .map_err(|error| error.to_string())
    });
    if let Err(error) = applied {
        return fail(format!("verified progress projection failed: {error}"));
    }
    state.last_verified_evidence = Some(format!(
        "converge-check:pass;boundary-state-recording:pass;task:{task}"
    ));
    if remaining_tasks.is_empty() {
        if state
            .checkpoint(
                format!("goal-backward-{task}"),
                CheckpointKind::GoalBackward,
                None,
            )
            .is_err()
        {
            return fail("goal-backward checkpoint failed");
        }
        let checkpoint_id = state
            .checkpoint
            .as_ref()
            .map(|c| c.checkpoint_id.clone())
            .unwrap_or_default();
        state.next_action = NextAction::AwaitOrchestrator { checkpoint_id };
    } else {
        state.revision = state.revision.saturating_add(1);
    }
    if let Err(error) = atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default()) {
        return fail(format!("convergence evidence persistence failed: {error}"));
    }
    println!("{}", state.bounded_status());
    ExitCode::Success
}

fn resume_test_audit(
    args: &EntryArgs,
    path: &Path,
    state: &mut CoordinatorState,
    prompt: &Path,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    custody: Option<&OperationCustody>,
    recovered_regressions: bool,
) -> ExitCode {
    let task = args.task.as_deref().unwrap_or_default();
    let worktree = match pipeline::support::worktree_root::current_worktree_root() {
        Ok(worktree) => worktree,
        Err(error) => return fail(error.to_string()),
    };
    let text = fs::read_to_string(prompt).unwrap_or_default();
    let bounded = match pipeline::task_spec::acceptance_mode(&text, task) {
        Ok(mode) => mode.is_some(),
        Err(error) => return fail(error.to_string()),
    };
    let audit = crate::commands::run_state::audit_requirement::audit_requirement_for(
        &worktree, &text, task,
    );
    if args.phase == "audit" {
        if let Some(reason) = crate::commands::dispatch::audit_open_refusal(task, &audit) {
            eprintln!("gal pipeline: AUDIT refused: {reason}");
            return ExitCode::Error;
        }
    }
    if args.phase == "test" && !bounded {
        match crate::commands::documentation_verification::request_checkpoint(
            custody.expect("writing entry holds operation custody"),
            state,
            &worktree,
            prompt,
            &text,
            task,
        ) {
            Ok(true) => {
                if let Err(error) =
                    atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default())
                {
                    return fail(error.to_string());
                }
                println!("{}", state.bounded_status());
                return ExitCode::Success;
            }
            Ok(false) => {}
            Err(error) => return fail(error),
        }
    } else if args.phase == "audit" && audit.required && !bounded {
        if let Err(error) = crate::commands::documentation_verification::require_audit_evidence(
            &worktree, prompt, &text, task,
        ) {
            eprintln!(
                "{}",
                crate::commands::documentation_verification::documentation_audit_refusal_line(
                    &error
                )
            );
            return ExitCode::Error;
        }
    }
    if retry_ceiling_blocks(state) {
        if let Err(error) =
            atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default())
        {
            return fail(format!("retry ceiling persistence failed: {error}"));
        }
        println!("{}", state.bounded_status());
        return fail("retry limit exhausted; refusing further provider starts");
    }
    for phase in guarded_phase_list(&args.phase, audit.required) {
        let route = (phase == args.phase)
            .then(|| args.route_binding.clone())
            .flatten();
        let (result, verdict) = match guarded_phase_dispatch(
            state,
            path,
            prompt,
            task,
            phase,
            repair,
            route,
            custody.expect("writing entry holds operation custody"),
            recovered_regressions && phase == "test",
        ) {
            Ok(outcome) => outcome,
            Err(error) => return fail(error),
        };
        if state.has_pending_host_checkpoint() {
            return result;
        }
        if let Err(error) = sync_retry_handoff(state, prompt, task, phase, verdict) {
            return fail(error);
        }
        if matches!(
            state.next_action,
            NextAction::Blocked { .. } | NextAction::RetryTask { .. }
        ) {
            if let NextAction::RetryTask {
                task_id, attempt, ..
            } = state.next_action.clone()
            {
                state.next_action = NextAction::RetryTask {
                    task_id,
                    phase: "fix".into(),
                    attempt,
                };
                if let Err(error) =
                    atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default())
                {
                    return fail(format!("retry action persistence failed: {error}"));
                }
            }
            println!("{}", state.bounded_status());
            return if result == ExitCode::Success {
                ExitCode::Success
            } else {
                result
            };
        }
    }
    state.phase = "converge".into();
    if let Some(action) = next_action_after_pass(task, "audit", audit.required) {
        state.next_action = action;
    }
    if let Err(error) = atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default()) {
        return fail(format!("convergence action persistence failed: {error}"));
    }
    println!("{}", state.bounded_status());
    ExitCode::Success
}

#[allow(clippy::too_many_arguments)]
fn resume(
    args: &EntryArgs,
    root: &Path,
    path: &Path,
    state: &mut CoordinatorState,
    custody: Option<&OperationCustody>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
    recovered_regressions: bool,
    fix_successor: Option<&test_engine::operation_record::RecoverySuccessor>,
) -> ExitCode {
    if let Err(code) = resume_refusals(args, root, state, observation) {
        return code;
    }
    let (prompt, oversized_close) = match resume_entry_latch(args, root, state, observation) {
        Ok(latch) => latch,
        Err(code) => return code,
    };
    if let Err(code) = record_resume_state(args, state, path, &prompt) {
        return code;
    }
    if matches!(args.phase.as_str(), "implement" | "fix") {
        let task = args.task.as_deref().unwrap_or_default();
        return implement_segment(
            state,
            path,
            root,
            &prompt,
            task,
            args.phase == "fix",
            repair,
            args.route_binding.clone(),
            custody.expect("writing entry holds operation custody"),
            fix_successor,
        );
    }
    if args.phase == "converge" {
        return resume_converge(
            args,
            root,
            path,
            state,
            &prompt,
            observation,
            oversized_close,
        );
    }
    if matches!(args.phase.as_str(), "test" | "audit") {
        return resume_test_audit(
            args,
            path,
            state,
            &prompt,
            repair,
            custody,
            recovered_regressions,
        );
    }
    fail(format!("unhandled guarded resume phase '{}'", args.phase))
}

struct RecoveryPaths {
    directory: PathBuf,
    operation_dir: PathBuf,
    successor: PathBuf,
}

struct ObservedRecovery<'a> {
    claim: serde_json::Value,
    fact: pipeline::coordinator::RecoveryTerminalFact,
    worktree: &'a Path,
    evidence: Vec<u8>,
    observed: OperationRecoveryRequest,
}

fn verify_recovery_lineage(
    args: &EntryArgs,
    binding: &RecoveryBinding,
    root: &Path,
    state: &CoordinatorState,
) -> Result<RecoveryPaths, ExitCode> {
    if let Err(error) = require_supported_recovery_contract(args) {
        return Err(fail(error));
    }
    if [
        &binding.request.task_id,
        &binding.request.operation_key,
        &binding.request.predecessor_attempt_id,
    ]
    .iter()
    .any(|part| {
        part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }) {
        return Err(fail("invalid recovery path component"));
    }
    let directory = root
        .join(&binding.request.task_id)
        .join("operations")
        .join(&binding.request.operation_key)
        .join(&binding.request.predecessor_attempt_id);
    let initial_claim = match fs::read(directory.join("claim.json"))
        .map_err(|e| e.to_string())
        .and_then(|bytes| test_engine::operation_record::parse_operation_claim(&bytes))
    {
        Ok(claim) => claim,
        Err(error) => return Err(fail(error)),
    };
    let lineage = match initial_claim["original_lineage_id"].as_str() {
        Some(id)
            if !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            id
        }
        _ => return Err(fail("invalid recovery lineage")),
    };
    let operation_dir = directory.parent().unwrap();
    let original_claim = match fs::read(operation_dir.join(lineage).join("claim.json"))
        .map_err(|e| e.to_string())
        .and_then(|bytes| test_engine::operation_record::parse_operation_claim(&bytes))
    {
        Ok(claim) => claim,
        Err(error) => return Err(fail(error)),
    };
    if original_claim["attempt_id"] != lineage
        || original_claim["original_lineage_id"] != lineage
        || !original_claim["predecessor_attempt_id"].is_null()
    {
        return Err(fail("recovery original lineage mismatch"));
    }
    let successor = operation_dir
        .join("lineages")
        .join(lineage)
        .join("successor.json");
    match fs::symlink_metadata(&successor) {
        Ok(_) => return Err(fail("recovery successor already exists")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(fail(format!("recovery successor unavailable: {error}"))),
    }
    if initial_claim["attempt_id"] != lineage {
        return Err(fail("recovery successor already exists"));
    }
    if let Err(error) = test_engine::operation_record::verify_recovery_binding(
        &directory,
        &binding.request,
        &state.active_attempt,
    ) {
        return Err(fail(error));
    }
    Ok(RecoveryPaths {
        operation_dir: operation_dir.to_path_buf(),
        directory,
        successor,
    })
}

fn observe_recovery_terminal<'a>(
    binding: &RecoveryBinding,
    root: &'a Path,
    state: &CoordinatorState,
    directory: &Path,
) -> Result<ObservedRecovery<'a>, ExitCode> {
    let claim = match fs::read(directory.join("claim.json"))
        .map_err(|e| e.to_string())
        .and_then(|bytes| test_engine::operation_record::operation_parse_json(&bytes))
    {
        Ok(claim) => claim,
        Err(error) => return Err(fail(error)),
    };
    let owner_alive = recovery_owner_alive(&claim["owner"]);
    let fact =
        match test_engine::operation_record::classify_recovery_terminal(directory, owner_alive) {
            Ok(fact) => fact,
            Err(error) => return Err(fail(error)),
        };
    let worktree = match root.parent().and_then(Path::parent).and_then(Path::parent) {
        Some(path) => path,
        None => return Err(fail("recovery worktree unavailable")),
    };
    let evidence = match fs::read(worktree.join(&binding.recovery_evidence)) {
        Ok(bytes) if bytes.len() as u64 <= MAX_RECORD => bytes,
        _ => return Err(fail("recovery evidence unavailable")),
    };
    let record = &claim["binding"];
    let observed = OperationRecoveryRequest {
        expected_revision: state.revision,
        operation: match record["authority"]["kind"].as_str() {
            Some("regression") => RecoveryOperationKind::Regression,
            Some("fix") => RecoveryOperationKind::Fix,
            _ => return Err(fail("invalid recovery operation")),
        },
        plan_scope: record["plan_scope"].as_str().unwrap_or_default().into(),
        run_id: record["run_id"].as_str().unwrap_or_default().into(),
        task_id: record["task_id"].as_str().unwrap_or_default().into(),
        phase: record["phase"].as_str().unwrap_or_default().into(),
        predecessor_attempt_id: claim["attempt_id"].as_str().unwrap_or_default().into(),
        operation_key: claim["operation_key"].as_str().unwrap_or_default().into(),
        prompt_sha256: record["prompt_sha256"].as_str().unwrap_or_default().into(),
        execution_binding_sha256: record["execution_binding_sha256"]
            .as_str()
            .unwrap_or_default()
            .into(),
        commit: match std::process::Command::new("git")
            .current_dir(worktree)
            .args(["rev-parse", "HEAD"])
            .output()
        {
            Ok(output) if output.status.success() => {
                String::from_utf8_lossy(&output.stdout).trim().into()
            }
            _ => return Err(fail("current commit unavailable")),
        },
        recovery_evidence_sha256: digest(&evidence),
    };
    if observed != binding.request {
        return Err(fail("recovery observed binding mismatch"));
    }
    Ok(ObservedRecovery {
        claim,
        fact,
        worktree,
        evidence,
        observed,
    })
}

fn verify_fix_recovery(
    binding: &RecoveryBinding,
    state: &CoordinatorState,
    worktree: &Path,
    record: &serde_json::Value,
) -> Result<(), ExitCode> {
    let prompt = PathBuf::from(record["canonical_prompt_path"].as_str().unwrap_or_default());
    let expected_prompt = worktree
        .join(".dev/plans")
        .join(format!("{}.prompt.md", state.plan_scope));
    if fs::canonicalize(&expected_prompt).ok() != fs::canonicalize(&prompt).ok() {
        return Err(fail("recovery fix prompt path mismatch"));
    }
    let phase = match state.active_attempt.as_ref() {
        Some(attempt) => attempt.phase.clone(),
        None => return Err(fail("recovery driver attempt unavailable")),
    };
    let current = match crate::commands::dispatch::recompute_fix_binding(
        worktree,
        &prompt,
        &binding.request.task_id,
        &phase,
    ) {
        Ok(current) => current,
        Err(error) => return Err(fail(format!("recovery fix binding unavailable: {error}"))),
    };
    if &current != record {
        let field = if current["authority"] != record["authority"] {
            "authority"
        } else if current["baseline_sha256"] != record["baseline_sha256"] {
            "baseline"
        } else {
            "binding"
        };
        return Err(fail(format!(
            "recovery fix {field} differs from the predecessor operation"
        )));
    }
    Ok(())
}

fn plan_recovery_transition(
    binding: &RecoveryBinding,
    state: &CoordinatorState,
    directory: &Path,
    claim: &serde_json::Value,
    fact: pipeline::coordinator::RecoveryTerminalFact,
    observed: OperationRecoveryRequest,
    fix_recovery: bool,
) -> Result<(CoordinatorState, String), ExitCode> {
    let lineage = claim["original_lineage_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let successor_exists = false;
    let mut driver_attempt: Option<pipeline::coordinator::ActiveAttempt> =
        match serde_json::from_value(claim["driver_attempt"].clone()) {
            Ok(driver) => driver,
            Err(error) => return Err(fail(format!("invalid recovery driver: {error}"))),
        };
    let result = match fs::read(directory.join("result.json"))
        .map_err(|e| e.to_string())
        .and_then(|bytes| test_engine::operation_record::parse_operation_result(&bytes))
    {
        Ok(result) => result,
        Err(error) => return Err(fail(error)),
    };
    let provider_not_launched = result["outcome"]["provider_not_launched"] == true;
    // The coordinator accepts a fix only under the phase `implement`,
    // while the guarded fix envelope carries the phase `fix`. The pure
    // transition runs on a view with the phase `implement`, and the
    // persisted state keeps its own phase.
    let renamed_phase = fix_recovery && state.phase == "fix";
    let mut transition_state = state.clone();
    let mut transition_request = binding.request.clone();
    let mut observed = observed;
    if renamed_phase {
        let rename = |phase: &mut String| {
            if phase == "fix" {
                *phase = "implement".into();
            }
        };
        rename(&mut transition_state.phase);
        rename(&mut transition_request.phase);
        rename(&mut observed.phase);
        if let Some(attempt) = transition_state.active_attempt.as_mut() {
            rename(&mut attempt.phase);
        }
        if let Some(attempt) = driver_attempt.as_mut() {
            rename(&mut attempt.phase);
        }
        match &mut transition_state.next_action {
            NextAction::StartTask { phase, .. }
            | NextAction::ResumeTask { phase, .. }
            | NextAction::RetryTask { phase, .. } => rename(phase),
            _ => {}
        }
    }
    let facts = OperationRecoveryFacts::new(
        observed,
        lineage.clone(),
        successor_exists,
        fact,
        driver_attempt,
        provider_not_launched,
    );
    println!("gal pipeline: verified recovery facts: {facts:?}");
    if let Err(error) = test_engine::operation_record::verify_recovery_binding(
        directory,
        &binding.request,
        &state.active_attempt,
    ) {
        return Err(fail(error));
    }
    let current_claim = match fs::read(directory.join("claim.json"))
        .map_err(|e| e.to_string())
        .and_then(|bytes| test_engine::operation_record::parse_operation_claim(&bytes))
    {
        Ok(value) => value,
        Err(error) => return Err(fail(error)),
    };
    if current_claim != *claim {
        return Err(fail("recovery claim changed during verification"));
    }
    match test_engine::operation_record::classify_recovery_terminal(
        directory,
        recovery_owner_alive(&current_claim["owner"]),
    ) {
        Ok(current) if current == fact => {}
        Ok(_) => return Err(fail("recovery terminal changed during verification")),
        Err(error) => return Err(fail(error)),
    }
    let mut recovered = transition_state;
    if let Err(error) = recovered.accept_operation_recovery(&transition_request, &facts) {
        return Err(fail(format!("recovery transition refused: {error}")));
    }
    if renamed_phase {
        recovered.phase = state.phase.clone();
        recovered.next_action = NextAction::ResumeTask {
            task_id: recovered.task_id.clone(),
            phase: state.phase.clone(),
        };
    }
    Ok((recovered, lineage))
}

#[allow(clippy::too_many_arguments)]
fn persist_recovery_successor(
    binding: &RecoveryBinding,
    path: &Path,
    state: &CoordinatorState,
    recovered: &CoordinatorState,
    paths: &RecoveryPaths,
    lineage: &str,
    evidence: &[u8],
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), ExitCode> {
    let operation_dir = paths.operation_dir.as_path();
    let successor = paths.successor.as_path();
    let request_bytes = match serde_json::to_vec(&binding.request) {
        Ok(bytes) => bytes,
        Err(error) => return Err(fail(format!("recovery request snapshot failed: {error}"))),
    };
    let successor_attempt = format!(
        "recovery_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    if let Err(error) = ensure_successor_attempt_unused(operation_dir, &successor_attempt)
        .and_then(|()| open_resumed_operation(observation))
    {
        return Err(fail(error));
    }
    let successor_record = json!({
        "schema_version": 1, "record_kind": "successor_v1",
        "operation_key": binding.request.operation_key,
        "original_lineage_id": lineage,
        "predecessor_attempt_id": binding.request.predecessor_attempt_id,
        "successor_attempt_id": successor_attempt,
        "request_sha256": digest(&request_bytes),
        "investigation_sha256": digest(evidence),
        "old_revision": state.revision, "new_revision": recovered.revision,
    });
    let bytes = match serde_json::to_vec_pretty(&successor_record) {
        Ok(bytes) => bytes,
        Err(error) => return Err(fail(format!("recovery successor encoding failed: {error}"))),
    };
    if let Err(error) = fs::create_dir_all(successor.parent().unwrap()) {
        return Err(fail(format!(
            "recovery successor directory failed: {error}"
        )));
    }
    use std::io::Write;
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(successor)
    {
        Ok(file) => file,
        Err(error) => return Err(fail(format!("recovery successor claim failed: {error}"))),
    };
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        return Err(fail(format!("recovery successor claim failed: {error}")));
    }
    #[cfg(test)]
    if let Err(error) = test_engine::operation_record::recovery_stage("successor claim saved") {
        return Err(fail(error));
    }
    if let Err(error) = atomic_write(
        path,
        &serde_json::to_vec_pretty(&recovered).unwrap_or_default(),
    ) {
        return Err(fail(format!(
            "recovery coordinator persistence failed: {error}"
        )));
    }
    #[cfg(test)]
    if let Err(error) = test_engine::operation_record::recovery_stage("coordinator persisted") {
        return Err(fail(error));
    }
    println!("recovery successor created");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn continue_after_recovery(
    args: &EntryArgs,
    binding: &RecoveryBinding,
    root: &Path,
    custody: Option<&OperationCustody>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
    record: &serde_json::Value,
    fix_recovery: bool,
    successor: &Path,
    worktree: &Path,
) -> Option<ExitCode> {
    let successor_record: serde_json::Value = match fs::read(successor)
        .map_err(|e| e.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
    {
        Ok(record) => record,
        Err(error) => return Some(fail(error)),
    };
    let identity = test_engine::operation_record::RecoverySuccessor {
        operation_key: successor_record["operation_key"]
            .as_str()
            .unwrap_or_default()
            .into(),
        attempt_id: successor_record["successor_attempt_id"]
            .as_str()
            .unwrap_or_default()
            .into(),
        original_lineage_id: successor_record["original_lineage_id"]
            .as_str()
            .unwrap_or_default()
            .into(),
        predecessor_attempt_id: successor_record["predecessor_attempt_id"]
            .as_str()
            .unwrap_or_default()
            .into(),
    };
    let prompt = PathBuf::from(record["canonical_prompt_path"].as_str().unwrap_or_default());
    if fix_recovery {
        let Some(custody) = custody else {
            return Some(ExitCode::Success);
        };
        let resume = EntryArgs {
            prompt,
            phase: "fix".into(),
            task: Some(binding.request.task_id.clone()),
            action: ContinuationAction::Resume,
            host_resume: None,
            recovery: None,
            phase_supplied: true,
            route_binding: None,
        };
        return continuation(
            &resume,
            root,
            Some(custody),
            repair,
            observation,
            false,
            Some(&identity),
        );
    }
    if let Err(error) = crate::commands::dispatch::run_task_regressions(
        worktree,
        &prompt,
        &binding.request.task_id,
        &binding.request.run_id,
        &binding.request.execution_binding_sha256,
        None,
        Some(&identity),
    ) {
        return Some(fail(error));
    }
    if let Some(custody) = custody {
        let resume = EntryArgs {
            prompt,
            phase: "test".into(),
            task: Some(binding.request.task_id.clone()),
            action: ContinuationAction::Resume,
            host_resume: None,
            recovery: None,
            phase_supplied: true,
            route_binding: args.route_binding.clone(),
        };
        return continuation(
            &resume,
            root,
            Some(custody),
            repair,
            observation,
            true,
            None,
        );
    }
    Some(ExitCode::Success)
}

fn recover_operation(
    args: &EntryArgs,
    root: &Path,
    path: &Path,
    state: &CoordinatorState,
    custody: Option<&OperationCustody>,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Option<ExitCode> {
    let binding = args.recovery.as_ref().expect("recovery binding");
    let paths = match verify_recovery_lineage(args, binding, root, state) {
        Ok(paths) => paths,
        Err(code) => return Some(code),
    };
    let ObservedRecovery {
        claim,
        fact,
        worktree,
        evidence,
        observed,
    } = match observe_recovery_terminal(binding, root, state, &paths.directory) {
        Ok(observed) => observed,
        Err(code) => return Some(code),
    };
    let record = &claim["binding"];
    let fix_recovery = observed.operation == RecoveryOperationKind::Fix;
    if fix_recovery {
        if let Err(code) = verify_fix_recovery(binding, state, worktree, record) {
            return Some(code);
        }
    }
    let (recovered, lineage) = match plan_recovery_transition(
        binding,
        state,
        &paths.directory,
        &claim,
        fact,
        observed,
        fix_recovery,
    ) {
        Ok(planned) => planned,
        Err(code) => return Some(code),
    };
    if let Err(code) = persist_recovery_successor(
        binding,
        path,
        state,
        &recovered,
        &paths,
        &lineage,
        &evidence,
        observation,
    ) {
        return Some(code);
    }
    continue_after_recovery(
        args,
        binding,
        root,
        custody,
        repair,
        observation,
        record,
        fix_recovery,
        &paths.successor,
        worktree,
    )
}

fn submit_checkpoint_receipt(
    root: &Path,
    path: &Path,
    state: &mut CoordinatorState,
    custody: Option<&OperationCustody>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> ExitCode {
    let receipt_path = root.join("orchestrator-receipt.json");
    if !receipt_path.is_file() {
        return fail("checkpoint receipt missing or invalid");
    }
    let lock_path = root.join(".coordinator-revision-lock");
    let _lock = match EntryLock::acquire(lock_path) {
        Ok(lock) => lock,
        Err(error) => {
            return fail(format!("coordinator revision lock unavailable: {error}"));
        }
    };
    let journal = root.join("projection-journal.json");
    if journal.exists() {
        if let Err(error) = crate::commands::report_capture::recover_run_journal(&journal) {
            return fail(format!(
                "pending projection journal recovery failed: {error}"
            ));
        }
    }
    *state = match read_bounded(path)
        .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
    {
        Ok(value) => value,
        Err(error) => {
            return fail(format!("coordinator unavailable after recovery: {error}"));
        }
    };
    let receipt_bytes = match fs::read(&receipt_path)
        .ok()
        .filter(|b| b.len() as u64 <= MAX_RECORD)
    {
        Some(bytes) => bytes,
        None => return fail("checkpoint receipt missing or invalid"),
    };
    let receipt: CheckpointReceipt = match serde_json::from_slice(&receipt_bytes) {
        Ok(value) => value,
        Err(_) => return fail("checkpoint receipt missing or invalid"),
    };
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output();
    let head = match head {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        _ => return fail("checkpoint receipt HEAD unavailable"),
    };
    let outcome = match state.checkpoint.as_ref().map(|c| c.kind) {
        Some(CheckpointKind::TaskQuality) => submit_task_quality(state, root, receipt, &head),
        Some(CheckpointKind::BoundaryWidening) => submit_boundary_widening(
            custody.expect("writing entry holds operation custody"),
            state,
            root,
            receipt,
            &head,
        ),
        Some(CheckpointKind::DocumentationVerification) => {
            crate::commands::documentation_verification::submit_checkpoint(
                custody.expect("writing entry holds operation custody"),
                state,
                root,
                receipt,
                &receipt_bytes,
                &head,
            )
        }
        Some(CheckpointKind::GoalBackward) => {
            Err("goal-backward checkpoint receipts are consumed by pipeline-handback-check".into())
        }
        _ => Err("checkpoint receipt task-quality or commit binding mismatch".into()),
    };
    if let Err(error) = outcome {
        return fail(error);
    }
    if let Err(error) = open_resumed_operation(observation) {
        return fail(error);
    }
    if let Err(error) = atomic_write(path, &serde_json::to_vec_pretty(&state).unwrap_or_default()) {
        return fail(error.to_string());
    }
    if let Err(error) = fs::remove_file(receipt_path) {
        return fail(format!("checkpoint receipt removal failed: {error}"));
    }
    println!("{}", state.bounded_status());
    ExitCode::Success
}
