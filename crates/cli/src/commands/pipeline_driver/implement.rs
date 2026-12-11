use super::*;

/// Run one implement segment for the guarded `implement` phase or, with
/// `fix_mode`, the guarded `fix` phase. Both share the claim, dispatch, and
/// boundary check. `fix_mode` first applies the retry ceiling, appends `--fix`
/// to the dispatch, and records a retry when the dispatch fails. That failure
/// skips the boundary check.
pub(super) fn implement_segment(
    state: &mut CoordinatorState,
    path: &Path,
    root: &Path,
    prompt: &Path,
    task: &str,
    fix_mode: bool,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    fix_successor: Option<&test_engine::operation_record::RecoverySuccessor>,
) -> ExitCode {
    // An executor failure of a fix dispatches the same role again inside this
    // call. The triage limit ends the loop, because each redispatch leaves one
    // record. A recovery successor applies to the first dispatch only.
    let mut release = None;
    loop {
        let mut next = None;
        let successor = if release.is_none() {
            fix_successor
        } else {
            None
        };
        let code = implement_attempt(
            state,
            path,
            root,
            prompt,
            task,
            fix_mode,
            repair,
            one_shot_route.clone(),
            custody,
            successor,
            release.take(),
            &mut next,
        );
        if next.is_none() {
            return code;
        }
        release = next;
    }
}

/// One `implement` attempt. `redispatch` is set when an executor failure of a
/// fix is redispatched with the release of its record.
#[allow(clippy::too_many_arguments)]
pub(super) fn implement_attempt(
    state: &mut CoordinatorState,
    path: &Path,
    root: &Path,
    prompt: &Path,
    task: &str,
    fix_mode: bool,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    fix_successor: Option<&test_engine::operation_record::RecoverySuccessor>,
    release: Option<crate::commands::dispatch::FixReplayRelease>,
    redispatch: &mut Option<crate::commands::dispatch::FixReplayRelease>,
) -> ExitCode {
    let coordinator_route_digest = one_shot_route
        .as_ref()
        .map(|binding| binding.digest().to_owned());
    if fix_mode && retry_ceiling_blocks(state) {
        if let Err(error) =
            atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        {
            return fail(format!("retry ceiling persistence failed: {error}"));
        }
        println!("{}", state.bounded_status());
        return fail("retry limit exhausted; refusing further provider starts");
    }
    let attempt_id = digest(
        format!(
            "{}:{}:{}",
            task,
            state.revision,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
        .as_bytes(),
    );
    let claim = if let Some(binding) = &one_shot_route {
        state.claim_attempt_routed(
            attempt_id.clone(),
            pipeline::coordinator::RouteBinding {
                version: 1,
                digest: binding
                    .digest()
                    .strip_prefix("sha256:")
                    .unwrap_or(binding.digest())
                    .to_owned(),
            },
        )
    } else {
        state.claim_attempt(attempt_id.clone())
    };
    if claim.is_err() {
        return fail("implement attempt claim failed");
    }
    if let Err(error) = atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default()) {
        return fail(format!("implement claim persistence failed: {error}"));
    }
    if state
        .bind_process(
            std::process::id(),
            dispatch::dispatch::process_birth_identity(std::process::id()),
        )
        .is_err()
    {
        return fail("implement attempt bind failed");
    }
    if let Err(error) = atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default()) {
        return fail(format!("implement bind persistence failed: {error}"));
    }
    let mut dispatch_args = vec![
        "pipeline".into(),
        prompt.to_string_lossy().into_owned(),
        "--phase".into(),
        "implement".into(),
        "--task".into(),
        task.to_string(),
    ];
    if state.pinned_mode.as_deref() == Some("host-subagent") {
        dispatch_args.extend(["--dispatch".into(), "host-subagent".into()]);
    }
    if fix_mode {
        dispatch_args.push("--fix".into());
    }
    let mut fix_driver = if fix_mode {
        let Some(attempt) = state.active_attempt.clone() else {
            return fail("missing driver attempt");
        };
        let mut driver = crate::commands::dispatch::RegressionDriver::new(attempt, state.revision);
        driver.fix_successor = fix_successor.cloned();
        driver.fix_release = release;
        Some(driver)
    } else {
        None
    };
    let repo = repository_of(path);
    let head_before = repo.and_then(|repo| crate::commands::dispatch::host_head(repo).ok());
    let dispatched = crate::commands::dispatch::cmd_pipeline_inner_with_binding(
        &dispatch_args,
        repair,
        one_shot_route,
        Some(custody),
        fix_driver.as_mut(),
    );
    let published: CoordinatorState = match serde_json::from_value(match read_bounded(path) {
        Ok(v) => v,
        Err(e) => return fail(e),
    }) {
        Ok(published) => published,
        Err(error) => {
            return fail(format!("published coordinator invalid: {error}"));
        }
    };
    if published.has_pending_host_checkpoint() {
        return dispatched;
    }
    let host = state.pinned_mode.as_deref() == Some("host-subagent");
    // The typed kind of a failed fix dispatch, read before the host return.
    let failure = fix_driver
        .as_ref()
        .and_then(|driver| driver.phase_failure().cloned());
    let route_stop = matches!(
        failure,
        Some(pipeline::phase_failure::PhaseFailure::RouteUnresolvable(_))
    );
    if host && !route_stop {
        // The terminal records of a fix that stopped before the OPEN boundary
        // are published while the envelope stays open, which is the state an
        // explicit recovery accepts.
        if let Some(driver) = fix_driver.take() {
            if let Err(error) = driver.close(state.revision) {
                return fail(error);
            }
        }
        return fail("host dispatch did not publish a checkpoint");
    }
    let write_closed = |state: &CoordinatorState,
                        driver: Option<crate::commands::dispatch::RegressionDriver>|
     -> Result<(), String> {
        match driver {
            Some(driver) => publish_guarded_close(state, path, driver, "implement"),
            None => atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
                .map_err(|error| error.to_string()),
        }
    };
    let label = if fix_mode {
        "implement-fix-dispatch"
    } else {
        "implement-dispatch"
    };
    if fix_mode && dispatched != ExitCode::Success {
        if state
            .finish_attempt(
                &attempt_id,
                Some(format!(
                    "{label}:{dispatched:?};boundary:skipped{}",
                    coordinator_route_digest
                        .as_deref()
                        .map(|digest| format!(";route_digest={digest}"))
                        .unwrap_or_default()
                )),
            )
            .is_err()
        {
            return fail("implement attempt finish failed");
        }
        match &failure {
            Some(pipeline::phase_failure::PhaseFailure::RouteUnresolvable(reason)) => {
                stop_unresolvable_route(state, "fix", reason);
            }
            Some(pipeline::phase_failure::PhaseFailure::Executor) => {
                let head_holds = head_before.is_some()
                    && head_before
                        == repo.and_then(|repo| crate::commands::dispatch::host_head(repo).ok());
                let fingerprint = fix_driver
                    .as_ref()
                    .and_then(|driver| driver.dispatched_fix_fingerprint().map(str::to_owned));
                match redispatch_fix(state, path, task, &attempt_id, fingerprint, head_holds) {
                    Ok(next) => *redispatch = next,
                    Err(error) => return fail(error),
                }
            }
            _ => {
                state.record_retry("fix-dispatch-failed".into());
            }
        }
        if let Err(error) = write_closed(state, fix_driver.take()) {
            return fail(format!("fix dispatch persistence failed: {error}"));
        }
        println!("{}", state.bounded_status());
        return dispatched;
    }
    let boundary_receipt = root.join(format!("{attempt_id}-boundary.receipt.md"));
    let boundary_args = vec![
        "boundary-check".into(),
        prompt.to_string_lossy().into_owned(),
        "--task".into(),
        task.to_string(),
        "--receipt".into(),
        boundary_receipt.to_string_lossy().into_owned(),
    ];
    let boundary = crate::commands::boundary_check::cmd_boundary_check(&boundary_args);
    let boundary_text = fs::read_to_string(&boundary_receipt).unwrap_or_default();
    let passed = boundary == ExitCode::Success && boundary_text.contains("pass");
    if state
        .finish_attempt(
            &attempt_id,
            Some(format!(
                "{label}:{dispatched:?};boundary:{}{}",
                if passed { "pass" } else { "fail" },
                coordinator_route_digest
                    .as_deref()
                    .map(|digest| format!(";route_digest={digest}"))
                    .unwrap_or_default()
            )),
        )
        .is_err()
    {
        return fail("implement attempt finish failed");
    }
    if passed {
        let worktree = match pipeline::support::worktree_root::current_worktree_root() {
            Ok(worktree) => worktree,
            Err(error) => return fail(error.to_string()),
        };
        if let Err(error) = queue_test_verification(custody, state, &worktree, prompt, task) {
            return fail(error);
        }
    } else {
        let head = match pipeline::support::worktree_root::current_worktree_root()
            .map_err(|error| format!("repository path unavailable: {error}"))
            .and_then(|worktree| crate::commands::dispatch::host_head(&worktree))
        {
            Ok(head) => head,
            Err(error) => return fail(error),
        };
        if state
            .checkpoint(
                format!("boundary-widening-{attempt_id}"),
                CheckpointKind::BoundaryWidening,
                Some(head),
            )
            .is_err()
        {
            return fail("boundary widening checkpoint failed");
        }
    }
    if let Err(error) = write_closed(state, fix_driver.take()) {
        return fail(format!("implement terminal persistence failed: {error}"));
    }
    println!("{}", state.bounded_status());
    dispatched
}

pub(super) fn publish_host_terminal(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // Publish the digest first so a crash immediately after the log rename is recoverable.
    atomic_write(
        &path.with_extension("terminal.sha256"),
        digest(bytes).as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    atomic_write(path, bytes).map_err(|e| e.to_string())
}

pub(super) fn resume_host(
    root: &Path,
    binding: ResumeHostSubagent,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), String> {
    use dispatch::host_attempt_state::{HostAttemptState, HostTerminalState};
    let _lock = EntryLock::acquire(root.join(".coordinator-revision-lock"))
        .map_err(|e| format!("coordinator revision lock unavailable: {e}"))?;
    let path = root.join("coordinator.json");
    let mut state: CoordinatorState =
        serde_json::from_value(read_bounded(&path)?).map_err(|e| e.to_string())?;
    let custody = state
        .resume_host_subagent(binding.clone())
        .map_err(|e| e.to_string())?;
    let worktree = pipeline::support::worktree_root::current_worktree_root()
        .and_then(fs::canonicalize)
        .map_err(|e| e.to_string())?;
    let executable = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| e.to_string())?;
    if state.execution_binding.as_ref()
        != Some(&coordinator_execution_binding(
            &state.plan_scope,
            &worktree,
            &executable,
        )?)
    {
        return Err("coordinator execution binding mismatch".into());
    }
    let task_scope = root.join(&state.task_id);
    let manifest_path = HostAttemptState::manifest_path_for(&task_scope, &binding.attempt_id)
        .map_err(|e| e.to_string())?;
    let manifest =
        HostAttemptState::load(&manifest_path, &binding.attempt_id).map_err(|e| e.to_string())?;
    if fs::canonicalize(&manifest.worktree).map_err(|e| e.to_string())? != worktree {
        return Err("host manifest worktree mismatch".into());
    }
    manifest
        .matches_identity(
            &manifest.worktree,
            &binding.task_id,
            &binding.phase,
            state.pinned_host.as_deref().unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
    if manifest.profile != "codex_stop_v1"
        || manifest.run_id != binding.run_id
        || manifest.prompt_sha256.as_deref() != Some(&binding.prompt_sha256)
        || safe_scope(&manifest.prompt)? != state.plan_scope
        || binding.commit.as_deref() != Some(&crate::commands::dispatch::host_head(&worktree)?)
    {
        return Err("host manifest binding mismatch".into());
    }
    let task_scope = manifest
        .worktree
        .join(".dev/pipeline")
        .join(&state.plan_scope)
        .join(&state.task_id);
    let terminal_before = fs::read(&manifest.log_path).map_err(|e| e.to_string())?;
    let log = String::from_utf8_lossy(&terminal_before);
    let field = |key: &str| {
        log.lines()
            .take_while(|line| *line != "---STDOUT---")
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| *name == key)
                    .map(|(_, value)| value.trim())
            })
    };
    let completed = field("terminal_state") == Some("completed");
    // Set when this close published a no-writeback log that the committed-task witness
    // accepted. The terminal then reads as no-writeback instead of completed.
    let mut no_writeback_passed = false;
    if !completed {
        if state
            .host_subagent
            .as_ref()
            .and_then(|h| h.terminal_digest.as_ref())
            .is_some()
        {
            return Err("attached host terminal is missing".into());
        }
        let snapshot = fs::read(&manifest.snapshot_path).map_err(|e| e.to_string())?;
        if manifest.snapshot_sha256.as_deref() != Some(&digest(&snapshot)) {
            return Err("host snapshot digest mismatch".into());
        }
        open_resumed_operation(observation)?;
        let placement_kind = std::cell::Cell::new(None);
        let mut placement = guarded_host_placement(&manifest, &snapshot, repair, &placement_kind);
        let home = gal_foundation::paths::user_home().ok_or("host home unavailable")?;
        let closed = dispatch::run::close_host_attempt_with_typed_placement(
            &manifest.worktree,
            &task_scope,
            &manifest.task,
            &manifest.attempt_id,
            &manifest.task,
            &manifest.phase,
            &manifest.host,
            &binding.session_ref,
            &home,
            projection::ORCHESTRATED_ONLY_GOLEM_NAMES,
            &mut placement,
            &dispatch::run::HostAttemptCloseHooks {
                publish_terminal: publish_host_terminal,
                // A fix phase keeps a no-change close as an executor failure. Only an
                // implement phase publishes the log and lets the witness decide.
                publish_no_writeback: state.phase == "implement",
                prompt_contract_digest: Some(pipeline::task_spec::prompt_contract_digest),
                ..Default::default()
            },
        );
        // The same decision as the legacy close, made before the failure kind is asked.
        let witness_passed = state.phase == "implement"
            && closed.as_ref().err() == Some(&dispatch::run::HostAttemptCloseError::NoWriteback)
            && crate::commands::dispatch::host_no_writeback_close_outcome(
                &manifest.worktree,
                &manifest.prompt,
                &manifest.task,
                &manifest.phase,
                &dispatch::run::HostAttemptCloseError::NoWriteback,
            )
            .0 == ExitCode::Success;
        no_writeback_passed = witness_passed;
        let closed = if witness_passed {
            Ok(())
        } else {
            closed.map(|_| ())
        };
        if closed.is_ok() {
            crate::commands::run_state::attempt_usage::capture_attempt_usage(
                &manifest.worktree,
                Some(manifest.prompt.as_path()),
                &manifest.attempt_id,
                Some(manifest.log_path.as_path()),
                None,
            );
            crate::commands::dispatch::capture_host_child_usage(
                &manifest.worktree,
                manifest.prompt.as_path(),
                &manifest.attempt_id,
                &manifest.task,
                &manifest.phase,
                &manifest.started_at,
                &binding.session_ref,
            );
        } else if closed.as_ref().err() == Some(&dispatch::run::HostAttemptCloseError::Session) {
            eprintln!(
                "gal usage: usage not collected for attempt {}: the host session was not verified, so the attempt is left to explicit collection",
                manifest.attempt_id
            );
        }
        // The typed kind of a failed close decides the resend action. The kind
        // never comes from the error text.
        if let Err(error) = &closed {
            let failure = host_resume_failure(error, &state.phase, placement_kind.take());
            host_rejection_follow_up(&mut state, &path, &manifest, &failure)?;
        }
        closed.map_err(|e| e.to_string())?;
    }
    let terminal = fs::read(&manifest.log_path).map_err(|e| e.to_string())?;
    let terminal_digest = digest(&terminal);
    let expected = fs::read_to_string(manifest.log_path.with_extension("terminal.sha256"))
        .map_err(|e| format!("host terminal digest unavailable: {e}"))?;
    let text = String::from_utf8_lossy(&terminal);
    let field = |key: &str| {
        text.lines()
            .take_while(|line| *line != "---STDOUT---")
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| *name == key)
                    .map(|(_, value)| value.trim())
            })
    };
    let reference = dispatch::host_session::HostSessionRef::parse(&binding.session_ref)
        .map_err(|e| e.to_string())?;
    let session = dispatch::host_session::verify(
        &reference,
        &manifest.worktree,
        &gal_foundation::paths::user_home().ok_or("host home unavailable")?,
        &manifest.started_at,
        &manifest.attempt_id,
        &manifest.phase,
        projection::ORCHESTRATED_ONLY_GOLEM_NAMES,
    )
    .map_err(|e| e.to_string())?;
    if terminal_digest != expected
        || field("terminal_state")
            != Some(if no_writeback_passed {
                "no-writeback"
            } else {
                "completed"
            })
        || field("attempt_id") != Some(&manifest.attempt_id)
        || field("task_id") != Some(&manifest.task)
        || field("phase") != Some(&manifest.phase)
        || field("host") != Some(&manifest.host)
        || field("session_id") != Some(&session.session_id)
    {
        return Err("host terminal binding or digest mismatch".into());
    }
    if state
        .host_subagent
        .as_ref()
        .and_then(|h| h.terminal_digest.as_deref())
        .is_some_and(|attached| attached != terminal_digest)
    {
        return Err("attached host terminal digest mismatch".into());
    }
    open_resumed_operation(observation)?;
    recover_host_cleanup(&manifest, &manifest_path)?;
    let custody = state
        .attach_host_subagent_terminal(
            custody,
            HostTerminalState::Completed,
            terminal_digest.clone(),
        )
        .map_err(|e| e.to_string())?;
    atomic_write(
        &path,
        &serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let judged_phase = state.phase.clone();
    let judged_task = state.task_id.clone();
    let judged = matches!(judged_phase.as_str(), "test" | "audit");
    // An unreadable prompt leaves AUDIT required.
    let audit_required = fs::read_to_string(&manifest.prompt).map_or(true, |text| {
        crate::commands::run_state::audit_requirement::audit_requirement_for(
            &manifest.worktree,
            &text,
            &judged_task,
        )
        .required
    });
    let verdict = host_consume_then_judge(
        &mut state,
        |state| {
            state
                .consume_host_subagent_checkpoint(custody, &terminal_digest)
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
        |state| {
            if !judged {
                return Ok(None);
            }
            let judgment = judge_phase_result(
                state,
                &PhaseResultInput {
                    path: &path,
                    prompt: &manifest.prompt,
                    task: &judged_task,
                    phase: &judged_phase,
                    dispatched: ExitCode::Success,
                    missing_host_checkpoint: false,
                    route_digest: None,
                    mode: AttemptCloseMode::HostConsumed,
                    attempt_id: &manifest.attempt_id,
                    dispatch_failure: None,
                },
            )?;
            let verdict = judgment.verdict;
            if let Some(
                failure @ (pipeline::failure_triage::FailureKind::Format
                | pipeline::failure_triage::FailureKind::ExecutorFailure),
            ) = judgment.kind
            {
                host_consumed_format_follow_up(
                    state,
                    &path,
                    &manifest,
                    &judged_task,
                    &judged_phase,
                    failure,
                )?;
            }
            host_judgment_follow_up(state, &judged_task, &judged_phase, verdict, audit_required);
            Ok(Some(verdict))
        },
        |state| {
            atomic_write(
                &path,
                &serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())
        },
    )?;
    if let Some(verdict) = verdict {
        sync_retry_handoff(
            &state,
            &manifest.prompt,
            &judged_task,
            &judged_phase,
            verdict,
        )?;
    }
    println!("{}", state.bounded_status());
    Ok(())
}
