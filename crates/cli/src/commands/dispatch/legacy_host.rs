use super::*;

pub(super) fn eligible_legacy_host_test(
    workdir: &Path,
    prompt: &Path,
    task_scope: &Path,
    task: &str,
) -> bool {
    let check = || -> Option<bool> {
        // A coordinator owns guarded continuations, never this legacy fallback.
        if task_scope.parent()?.join("coordinator.json").exists() {
            return Some(false);
        }
        let prompt_text = std::fs::read_to_string(prompt).ok()?;
        if !matches!(
            pipeline::task_spec::extract_open_retry_handoff(&prompt_text, task),
            Err(pipeline::task_spec::RetryHandoffError::NotFound { .. })
        ) {
            return Some(false);
        }
        let head = std::process::Command::new("git")
            .current_dir(workdir)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .ok()?;
        if !head.status.success() {
            return Some(false);
        }
        let head = std::str::from_utf8(&head.stdout).ok()?.trim();
        if head.is_empty() {
            return Some(false);
        }
        let relative_prompt = if prompt.is_absolute() {
            prompt.strip_prefix(workdir).ok()?
        } else {
            prompt
        };
        let excluded_prompt = format!(":(exclude){}", relative_prompt.to_str()?.replace('\\', "/"));
        let status = std::process::Command::new("git")
            .current_dir(workdir)
            .args([
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--",
                ".",
                &excluded_prompt,
            ])
            .output()
            .ok()?;
        if !status.status.success() || !status.stdout.is_empty() {
            return Some(false);
        }
        let mut newest = None;
        for dir in [task_scope.to_path_buf(), task_scope.join("host-attempts")] {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir != task_scope => continue,
                Err(_) => return None,
            };
            for entry in entries {
                let path = entry.ok()?.path();
                if !path.is_file() {
                    continue;
                }
                let Ok(body) = std::fs::read_to_string(path) else {
                    continue;
                };
                if body.lines().next() != Some("GAL-DISPATCH-LOG v1") {
                    continue;
                }
                let header = body.split("---STDOUT---").next()?;
                let field = |name: &str| {
                    header
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find_map(|(key, value)| (key.trim() == name).then_some(value.trim()))
                };
                if field("task_id") != Some(task) || field("phase") != Some("test") {
                    continue;
                }
                if field("executor") == Some("host-subagent") || field("host").is_some() {
                    return Some(false);
                }
                let start =
                    dispatch::host_session::epoch_seconds(field("timestamp_start")?).ok()?;
                let qualified = field("executor")
                    .is_some_and(|executor| !executor.is_empty() && executor != "host-subagent")
                    && matches!(
                        field("terminal_state"),
                        Some("timeout-midrun" | "workdir-changed")
                    )
                    && field("git_head") == Some(head);
                match newest {
                    Some((prior, _)) if start == prior => return Some(false),
                    Some((prior, _)) if start < prior => {}
                    _ => newest = Some((start, qualified)),
                }
            }
        }
        Some(newest.is_some_and(|(_, qualified)| qualified))
    };
    check().unwrap_or(false)
}

pub(super) fn extract_pipeline_route_options(
    args: &[String],
) -> Result<(Vec<String>, Option<dispatch::cli::OneShotRouteRequest>), String> {
    let mut clean = Vec::with_capacity(args.len());
    let mut route_args = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if matches!(
            args[i].as_str(),
            "--executor" | "--host-subagent" | "--model" | "--effort"
        ) {
            route_args.push(args[i].clone());
            i += 1;
            let value = args
                .get(i)
                .ok_or_else(|| format!("{} requires a value", route_args.last().unwrap()))?;
            route_args.push(value.clone());
        } else {
            clean.push(args[i].clone());
        }
        i += 1;
    }
    if route_args.is_empty() {
        return Ok((clean, None));
    }
    let (request, consumed) = dispatch::cli::parse_one_shot_route_options(&route_args)
        .map_err(|error| error.to_string())?;
    if consumed != route_args.len() {
        return Err("invalid one-shot pipeline route options".into());
    }
    Ok((clean, Some(request)))
}

pub(super) fn phase_arg(args: &[String]) -> &str {
    args.windows(2)
        .find(|pair| pair[0] == "--phase")
        .map(|pair| pair[1].as_str())
        .unwrap_or("implement")
}

pub(crate) fn host_head(worktree: &Path) -> Result<String, String> {
    let head = git_capture_in(worktree, &["rev-parse", "HEAD"]);
    if head == "unknown" {
        return Err("host HEAD unavailable".into());
    }
    Ok(head)
}

#[cfg(test)]
pub(super) fn accepted_pipeline_evidence(
    task_scope: &Path,
    run_id: &str,
    task: &str,
    phase: dispatch::stage::Phase,
    test_accepted_without_attempt: bool,
    recovery: Option<&crate::commands::run_state::accepted_evidence::RecoveredImplementation>,
) -> Result<AcceptedEvidence, String> {
    accepted_pipeline_evidence_inner(
        task_scope,
        run_id,
        task,
        phase,
        test_accepted_without_attempt,
        recovery,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn close_legacy_host_attempt(
    workdir: &Path,
    task_scope_dir: &Path,
    task: &str,
    phase: &str,
    host: &str,
    session_reference: &str,
    attempt_id: &str,
    placement: &mut dyn FnMut(&[u8]) -> Result<(), dispatch::run::HostAttemptPlacementFailure>,
) -> ExitCode {
    let manifest_path = match dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
        task_scope_dir,
        attempt_id,
    ) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal pipeline: host close failed: {error}");
            return ExitCode::Error;
        }
    };
    let manifest =
        match dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, attempt_id) {
            Ok(manifest) => manifest,
            Err(error) => {
                eprintln!("gal pipeline: host close failed: {error}");
                return ExitCode::Error;
            }
        };
    if manifest.profile != "legacy_interactive"
        || manifest.task != task
        || manifest.phase != phase
        || manifest.host != host
    {
        eprintln!(
            "gal pipeline: host close manifest does not match this legacy task, phase, and host"
        );
        return ExitCode::Usage;
    }
    let session_home = gal_foundation::paths::user_home();
    let result = dispatch::run::close_host_attempt_with_typed_placement(
        workdir,
        task_scope_dir,
        task,
        attempt_id,
        task,
        phase,
        host,
        session_reference,
        &match session_home {
            Some(home) => home,
            None => {
                eprintln!("gal pipeline: cannot resolve the user home directory for host close");
                return ExitCode::Usage;
            }
        },
        projection::ORCHESTRATED_ONLY_GOLEM_NAMES,
        placement,
        &dispatch::run::HostAttemptCloseHooks {
            publish_no_writeback: phase == "implement",
            prompt_contract_digest: Some(pipeline::task_spec::prompt_contract_digest),
            ..Default::default()
        },
    );
    match result {
        Ok(_) => {
            capture_attempt_usage(
                workdir,
                Some(manifest.prompt.as_path()),
                attempt_id,
                Some(manifest.log_path.as_path()),
                None,
            );
            capture_host_child_usage(
                workdir,
                manifest.prompt.as_path(),
                attempt_id,
                &manifest.task,
                &manifest.phase,
                &manifest.started_at,
                session_reference,
            );
            ExitCode::Success
        }
        Err(error) => {
            if error == dispatch::run::HostAttemptCloseError::NoWriteback {
                capture_attempt_usage(
                    workdir,
                    Some(manifest.prompt.as_path()),
                    attempt_id,
                    Some(manifest.log_path.as_path()),
                    None,
                );
                capture_host_child_usage(
                    workdir,
                    manifest.prompt.as_path(),
                    attempt_id,
                    &manifest.task,
                    &manifest.phase,
                    &manifest.started_at,
                    session_reference,
                );
                let (code, message) =
                    host_no_writeback_close_outcome(workdir, &manifest.prompt, task, phase, &error);
                eprintln!("{message}");
                return code;
            } else {
                eprintln!("gal pipeline: host close failed: {error}");
            }
            if error == dispatch::run::HostAttemptCloseError::Session {
                eprintln!(
                    "gal usage: usage not collected for attempt {attempt_id}: the host session was not verified, so the attempt is left to explicit collection"
                );
            }
            ExitCode::Error
        }
    }
}

/// Exit code and message for a host close that published a `no-writeback` log. An
/// `implement` close succeeds when the committed-task witness that converge-check applies
/// holds. Otherwise the close fails as a recorded `no-writeback`.
pub(in crate::commands) fn host_no_writeback_close_outcome(
    workdir: &Path,
    prompt_path: &Path,
    task: &str,
    phase: &str,
    error: &dispatch::run::HostAttemptCloseError,
) -> (ExitCode, String) {
    if phase == "implement"
        && crate::commands::converge_check::host_close_committed_witness(workdir, prompt_path, task)
    {
        return (
            ExitCode::Success,
            format!(
                "gal pipeline: host close passed on the committed-task witness: implement made no change to committed task {task}"
            ),
        );
    }
    (
        ExitCode::Error,
        format!("gal pipeline: host close recorded no-writeback: {error}"),
    )
}

/// Remove the last result block of `task` from the result section of `phase`
/// and keep every other byte. Returns `None` when the section has no block for
/// the task. A format resend calls this before it re-enters the phase.
pub(in crate::commands) fn remove_phase_result_section(
    prompt: &str,
    phase: &str,
    task: &str,
) -> Option<String> {
    let header = match phase {
        "test" => "## Test Results",
        "audit" => "## Review Results",
        _ => return None,
    };
    let lines: Vec<&str> = prompt.split_inclusive('\n').collect();
    let text = |index: usize| lines[index].trim_end_matches(['\r', '\n']);
    let start = (0..lines.len()).find(|index| text(*index).trim() == header)?;
    let end = (start + 1..lines.len())
        .find(|index| lines[*index].starts_with("## "))
        .unwrap_or(lines.len());
    let heading = format!("### [{task}]");
    let block_start = (start + 1..end).rfind(|index| text(*index).trim().starts_with(&heading))?;
    let block_end = (block_start + 1..end)
        .find(|index| lines[*index].starts_with("### "))
        .unwrap_or(end);
    let mut kept = String::with_capacity(prompt.len());
    lines[..block_start]
        .iter()
        .chain(&lines[block_end..])
        .for_each(|line| kept.push_str(line));
    Some(kept)
}
pub(in crate::commands) fn rejected_host_placement(
    cause: impl Into<String>,
) -> dispatch::run::HostAttemptPlacementFailure {
    dispatch::run::HostAttemptPlacementFailure {
        cause: cause.into(),
        outcome: dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite,
    }
}

pub(in crate::commands) fn uncertain_host_placement(
    cause: impl Into<String>,
) -> dispatch::run::HostAttemptPlacementFailure {
    dispatch::run::HostAttemptPlacementFailure {
        cause: cause.into(),
        outcome: dispatch::run::HostAttemptPlacementOutcome::MayHaveWritten,
    }
}

/// The id of the open host attempt of `phase` in `task_scope_dir`, if one exists. An attempt is
/// open while its log reports the `started` terminal state.
fn find_open_host_attempt(task_scope_dir: &Path, phase: dispatch::stage::Phase) -> Option<String> {
    let attempts = task_scope_dir.join("host-attempts");
    std::fs::read_dir(attempts)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let id = path
                .file_name()?
                .to_str()?
                .strip_suffix(".json")?
                .to_owned();
            let state = dispatch::host_attempt_state::HostAttemptState::load(&path, &id).ok()?;
            let log = std::fs::read_to_string(&state.log_path).ok()?;
            let open = log
                .lines()
                .find(|line| line.starts_with("terminal_state:"))
                .is_some_and(|line| line.trim_end().ends_with("started"));
            (open && state.phase == phase.as_str()).then_some(id)
        })
        .next()
}

/// Change the tier of the open attempt instead of opening a second one. The refusal names the
/// failed condition. A success ends the run like an open does.
fn update_open_attempt_tier(
    args: &dispatch::cli::DispatchArgs,
    task_scope_dir: &Path,
    attempt_id: &str,
    signals: dispatch::model_tier::TaskSignals,
    tier: dispatch::model_tier::ModelTier,
    reason: &str,
    prior_standard_failure: bool,
) -> Result<(), ExitCode> {
    let request = dispatch::run::HostAttemptTierUpdate {
        task_scope_dir,
        attempt_id,
        phase: args.phase,
        signals,
        tier,
        reason,
        routing_path: args.routing_path.as_ref(),
        prior_standard_failure,
        stdout_quiet: args.stdout_quiet,
    };
    match dispatch::run::update_host_attempt_tier(&request) {
        Ok(_) => Err(ExitCode::Success),
        Err(message) => {
            eprintln!("gal pipeline: tier update refused: {message}");
            Err(ExitCode::Error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_legacy_host_open(
    args: &mut dispatch::cli::DispatchArgs,
    workdir: &Path,
    task_scope_dir: &Path,
    prompt_path: &Path,
    task_id: &str,
    host: &str,
    run_id: String,
    attempt_token: &str,
    snapshot: &PromptSnapshot,
    spec: &str,
    effective_receipt: Option<&str>,
    tier_override: Option<dispatch::model_tier::ModelTier>,
    tier_reason: Option<String>,
    one_shot_route: Option<dispatch::cli::OneShotRouteRequest>,
) -> Result<(), ExitCode> {
    let documentation_verified = if args.phase == dispatch::stage::Phase::Audit {
        let text = std::fs::read_to_string(prompt_path).unwrap_or_default();
        let decision = crate::commands::run_state::audit_requirement::audit_requirement_for(
            workdir, &text, task_id,
        );
        if let Some(reason) = audit_open_refusal(task_id, &decision) {
            eprintln!("gal pipeline: AUDIT refused: {reason}");
            return Err(ExitCode::Error);
        }
        if pipeline::task_spec::acceptance_mode(&text, task_id).is_ok_and(|mode| mode.is_some()) {
            false
        } else {
            match crate::commands::documentation_verification::verified_task(
                workdir,
                prompt_path,
                &text,
                task_id,
            ) {
                Some(Ok(_)) => true,
                Some(Err(error)) => {
                    eprintln!(
                        "{}",
                        crate::commands::documentation_verification::documentation_audit_refusal_line(&error)
                    );
                    return Err(ExitCode::Error);
                }
                None => false,
            }
        }
    } else {
        false
    };
    let recovery = if matches!(
        args.phase,
        dispatch::stage::Phase::Test | dispatch::stage::Phase::Audit
    ) {
        let prompt_text = std::str::from_utf8(&snapshot.bytes).map_err(|error| {
            eprintln!("gal pipeline: cannot read recovery task contract: {error}");
            ExitCode::Usage
        })?;
        crate::commands::implementation_recovery::read_recovery(
            workdir,
            prompt_path,
            prompt_text,
            task_id,
        )
        .map_err(|error| {
            eprintln!("gal pipeline: implementation recovery evidence invalid: {error}");
            ExitCode::Usage
        })?
    } else {
        None
    };
    // Neither a verified documentation task nor the `thin` receipt of the TEST entry leaves a TEST
    // attempt log. The AUDIT entry has already run the evidence checks of both.
    let test_accepted_without_attempt = documentation_verified
        || (args.phase == dispatch::stage::Phase::Audit
            && std::str::from_utf8(&snapshot.bytes)
                .is_ok_and(|text| thin_gal_test_accepted(workdir, prompt_path, text, task_id)));
    let prompt_text_for_evidence = std::str::from_utf8(&snapshot.bytes).ok();
    let AcceptedEvidence {
        implement,
        test,
        failures,
        prior_standard_failure,
    } = match accepted_pipeline_evidence_inner(
        task_scope_dir,
        &run_id,
        task_id,
        args.phase,
        test_accepted_without_attempt,
        recovery.as_ref(),
        prompt_text_for_evidence.map(|text| (workdir, prompt_path, text)),
    ) {
        Ok(evidence) => evidence,
        Err(error) => {
            eprintln!("gal pipeline: cannot select accepted model prerequisites: {error}");
            return Err(ExitCode::Usage);
        }
    };
    let signals = dispatch::model_tier::TaskSignals {
        phase: args.phase,
        prior_failed_attempts: failures,
        implement,
        test,
    };
    if let (Some(tier), Some(reason)) = (tier_override, tier_reason.as_deref()) {
        if !task_scope_dir
            .parent()
            .is_some_and(|plan_scope| plan_scope.join("coordinator.json").is_file())
        {
            if let Some(open_attempt) = find_open_host_attempt(task_scope_dir, args.phase) {
                return update_open_attempt_tier(
                    args,
                    task_scope_dir,
                    &open_attempt,
                    signals,
                    tier,
                    reason,
                    prior_standard_failure,
                );
            }
        }
    }
    let task_scope = task_scope_dir.to_path_buf();
    // The attempt ID doubles as the native subagent name. Codex accepts only lowercase
    // letters, digits, and underscores there, so the ID uses no other character.
    let attempt_id = format!(
        "host_{}",
        attempt_token
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    );
    let mut state = dispatch::host_attempt_state::HostAttemptState {
        attempt_id: attempt_id.clone(),
        worktree: workdir.to_path_buf(),
        prompt: prompt_path.to_path_buf(),
        task: task_id.to_string(),
        phase: args.phase.as_str().to_string(),
        profile: "legacy_interactive".into(),
        run_id,
        host: host.to_string(),
        mode: "host-subagent".into(),
        spec_path: task_scope
            .join("host-attempts")
            .join(format!("{attempt_id}.spec.md")),
        spec_sha256: format!("{:x}", Sha256::digest(spec.as_bytes())),
        receipt_path: effective_receipt.map(|p| {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                workdir.join(p)
            }
        }),
        log_path: task_scope
            .join("host-attempts")
            .join(format!("{attempt_id}.log.md")),
        snapshot_path: snapshot.backup.clone(),
        // Host session verification requires millisecond precision.
        started_at: gal_foundation::time::now_timestamp().replace('Z', ".000Z"),
        model: String::new(),
        effort: None,
        tier: None,
        tier_source: None,
        override_reason: None,
        policy_applied: false,
        model_source: "default".into(),
        route_digest: None,
        prerequisite_refs: Vec::new(),
        failure_history: Vec::new(),
        observed_model: None,
        observed_effort: None,
        prompt_sha256: Some(snapshot.digest.clone()),
        prompt_contract_sha256: pipeline::task_spec::prompt_contract_digest(&snapshot.bytes),
        receipt_sha256: None,
        log_sha256: None,
        snapshot_sha256: Some(snapshot.digest.clone()),
        worktree_status_sha256: None,
        worktree_diff_sha256: None,
        receipt_format: Some(AUDIT_RECEIPT_FORMAT),
        open_head: None,
    };
    let coordinator_path = task_scope_dir.parent().unwrap().join("coordinator.json");
    if coordinator_path.is_file() {
        let bytes = std::fs::read(&coordinator_path).map_err(|_| ExitCode::Error)?;
        let coordinator: pipeline::coordinator::CoordinatorState =
            serde_json::from_slice(&bytes).map_err(|_| ExitCode::Error)?;
        if coordinator.profile != pipeline::coordinator::ContinuationProfile::CodexStopV1
            || coordinator.pinned_mode.as_deref() != Some("host-subagent")
            || coordinator.pinned_host.as_deref() != Some(host)
            || coordinator.task_id != task_id
            || coordinator.phase != args.phase.as_str()
            || coordinator.has_pending_host_checkpoint()
        {
            eprintln!(
                "gal pipeline: guarded host open custody mismatch: profile={:?}, mode={:?}, host={:?}, task={}, phase={}",
                coordinator.profile,
                coordinator.pinned_mode,
                coordinator.pinned_host,
                coordinator.task_id,
                coordinator.phase
            );
            return Err(ExitCode::Error);
        }
        let active = coordinator.active_attempt.as_ref().ok_or_else(|| {
            eprintln!("gal pipeline: guarded host open has no active attempt");
            ExitCode::Error
        })?;
        state.attempt_id = active.attempt_id.clone();
        state.profile = "codex_stop_v1".into();
        state.spec_path = task_scope
            .join("host-attempts")
            .join(format!("{}.spec.md", state.attempt_id));
        state.log_path = task_scope
            .join("host-attempts")
            .join(format!("{}.log.md", state.attempt_id));
    }
    args.pinned_mode = Some(dispatch::stage::DispatchMode::HostSubagent);
    args.pinned_host = Some(host.to_string());
    let mut options = dispatch::cli::HostAttemptOpenOptions {
        state: Some(state),
        prompt_snapshot: Some(snapshot.bytes.clone()),
        task_scope_dir: Some(task_scope),
        tier_override,
        override_reason: tier_reason.clone(),
        task_signals: Some(signals.clone()),
        prior_standard_failure,
        ..Default::default()
    };
    if let Some(request) = one_shot_route {
        let decision = dispatch::model_tier::compute_tier(&signals)
            .and_then(|decision| {
                dispatch::model_tier::apply_override(
                    decision,
                    args.phase,
                    tier_override,
                    tier_reason.as_deref(),
                )
            })
            .map_err(|_| ExitCode::Usage)?;
        let model = dispatch::model_tier::HostModelMap::load_default()
            .and_then(|map| map.resolve(host, decision.tier))
            .map_err(|_| ExitCode::Usage)?;
        options = options.with_one_shot_route(
            request,
            dispatch::cli::HostRouteCapability {
                host: host.to_owned(),
                model: Some(model.model),
                effort: model.effort,
                supports_model_selection: true,
                supports_effort_selection: true,
            },
        );
    }
    args.host_attempt = Some(options);
    Ok(())
}
