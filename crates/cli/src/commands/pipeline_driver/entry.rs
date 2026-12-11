use super::*;

pub(super) fn start_guarded_pipeline_observation(
    parsed: &EntryArgs,
    repo: &Path,
) -> Option<crate::commands::report_capture::PipelineObservation> {
    let text = fs::read_to_string(&parsed.prompt).unwrap_or_default();
    let task = parsed.task.clone().or_else(|| {
        pipeline::receipt::task_checkbox_projection(&text)
            .unchecked
            .into_iter()
            .next()
    });
    crate::commands::report_capture::PipelineObservation::start(
        repo,
        &parsed.prompt,
        observation_request(
            &format!("{:?}", parsed.action),
            task.as_deref(),
            &parsed.phase,
            &text,
        ),
    )
}

/// The observation record of one guarded entry. Its `allowed_files` is
/// telemetry only: when the task's Files field cannot be parsed, the array is
/// empty and `allowed_files_error` carries the reason.
pub(super) fn observation_request(
    action: &str,
    task: Option<&str>,
    phase: &str,
    prompt: &str,
) -> serde_json::Value {
    let (allowed_files, error) =
        match task.map(|task| pipeline::task_spec::parse_plan_task_files(prompt, task)) {
            Some(Ok(paths)) => (paths, None),
            Some(Err(error)) => (Vec::new(), Some(error.to_string())),
            None => (Vec::new(), None),
        };
    let mut request = json!({"command":"pipeline", "action":action,"task":task,"phase":phase,"allowed_files":allowed_files});
    if let Some(error) = error {
        request["allowed_files_error"] = json!(error);
    }
    request
}

pub(super) fn require_supported_recovery_contract(args: &EntryArgs) -> Result<(), String> {
    let Some(binding) = args.recovery.as_ref() else {
        return Ok(());
    };
    // Only the regression selection has a versioned bounded successor binding.
    // A fix operation does not depend on the acceptance mode.
    if binding.request.operation == RecoveryOperationKind::Fix {
        return Ok(());
    }
    let prompt = fs::read_to_string(&args.prompt)
        .map_err(|error| format!("recovery prompt unavailable: {error}"))?;
    match pipeline::task_spec::acceptance_mode(&prompt, &binding.request.task_id)
        .map_err(|error| error.to_string())?
    {
        None => Ok(()),
        Some(_) => Err("scope-gap: versioned recovery requires bounded successor binding".into()),
    }
}

pub(super) fn read_guarded_prompt(prompt: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    let canonical_prompt =
        fs::canonicalize(prompt).map_err(|error| format!("prompt unavailable: {error}"))?;
    let prompt_bytes =
        fs::read(&canonical_prompt).map_err(|error| format!("prompt unavailable: {error}"))?;
    Ok((canonical_prompt, prompt_bytes))
}

/// Run `gal pipeline`. Dispatch answers every invocation it can, and a guarded request goes to
/// the guarded task driver here.
pub(crate) fn cmd_pipeline(args: &[String]) -> ExitCode {
    match crate::commands::dispatch::enter_pipeline(args) {
        crate::commands::dispatch::PipelineEntry::Done(code) => code,
        crate::commands::dispatch::PipelineEntry::Guarded(mut request) => {
            cmd_guarded_pipeline_entry_inner(
                &request.args,
                &mut request.repair,
                request.one_shot_route,
                None,
            )
        }
    }
}

pub(crate) fn cmd_guarded_pipeline_entry_inner(
    args: &[String],
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&OperationCustody>,
) -> ExitCode {
    let mut parsed = match parse(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return ExitCode::Usage;
        }
    };
    parsed.route_binding = one_shot_route;
    if parsed.action == ContinuationAction::RecoverOperation && parsed.route_binding.is_some() {
        return fail("recovery does not accept one-shot route options");
    }
    if parsed.phase == "converge" && parsed.route_binding.is_some() {
        eprintln!("gal pipeline: converge does not accept one-shot route options");
        return ExitCode::Usage;
    }
    if let Err(error) = require_supported_recovery_contract(&parsed) {
        return fail(error);
    }
    if is_fresh_entry(&parsed) {
        let canonical_prompt = match read_guarded_prompt(&parsed.prompt) {
            Ok((canonical_prompt, _)) => canonical_prompt,
            Err(error) => return fail(error),
        };
        let scope = match safe_scope(&canonical_prompt) {
            Ok(scope) => scope,
            Err(error) => return fail(error),
        };
        let worktree = match pipeline::support::worktree_root::current_worktree_root()
            .and_then(fs::canonicalize)
        {
            Ok(worktree) => worktree,
            Err(error) => return fail(format!("worktree unavailable: {error}")),
        };
        let root = worktree.join(".dev/pipeline").join(&scope);
        if custody.is_none()
            && safe_scope(&parsed.prompt).is_ok_and(|raw_scope| raw_scope == scope)
            && fs::symlink_metadata(&root)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            let plugin = match std::env::var_os("PLUGIN_DATA") {
                Some(plugin) => PathBuf::from(plugin),
                None => return fail("host-continuation-not-ready: plugin grant store unavailable"),
            };
            if let Err(error) = read_grant_stores(&plugin, &root.join("codex-hook-grant.json")) {
                return fail(error);
            }
        }
    }
    let worktree = pipeline::support::worktree_root::current_worktree_root().ok();
    let owned_custody = match worktree.as_ref() {
        _ if custody.is_some() => None,
        Some(worktree) if parsed.action != ContinuationAction::Status => {
            let scope = match safe_scope(&parsed.prompt) {
                Ok(scope) => scope,
                Err(error) => return fail(error),
            };
            match OperationCustody::acquire(worktree, &scope) {
                Ok(token) => Some(token),
                Err(error) => return fail(error),
            }
        }
        _ => None,
    };
    let mut observation = worktree.as_ref().and_then(|repo| {
        let observe_before_grant = safe_scope(&parsed.prompt).ok().is_some_and(|scope| {
            let root = repo.join(".dev/pipeline").join(scope);
            root.is_dir()
                && (parsed.action != ContinuationAction::Entry
                    || pipeline::support::git_dir::git_common_dir_in(repo)
                        .ok()
                        .is_some_and(|common| {
                            !matches!(
                                crate::commands::run_state::run_binding::resolve_run(
                                    &common,
                                    &root.join("preflight.receipt.md"),
                                ),
                                crate::commands::run_state::run_binding::RunAssociation::None
                            )
                        }))
        });
        observe_before_grant
            .then(|| start_guarded_pipeline_observation(&parsed, repo))
            .flatten()
    });
    let coordinator = worktree.as_ref().and_then(|repo| {
        let scope = safe_scope(&parsed.prompt).ok()?;
        Some(
            repo.join(".dev/pipeline")
                .join(scope)
                .join("coordinator.json"),
        )
    });
    let read_coordinator = || coordinator.as_ref().and_then(|path| fs::read(path).ok());
    let next_action = |bytes: &Option<Vec<u8>>| {
        serde_json::from_slice::<CoordinatorState>(bytes.as_deref()?)
            .ok()
            .map(|state| state.next_action)
    };
    let before = read_coordinator();
    let result = guarded_pipeline_entry(
        parsed.clone(),
        repair,
        &mut observation,
        custody.or(owned_custody.as_ref()),
    );
    if let Some(mut observation) = observation {
        let mut ended = None;
        if parsed.action != ContinuationAction::Status {
            observation.refresh_association();
            let after = read_coordinator();
            // A refused run that changed nothing did not reach this decision itself.
            let decided = result == ExitCode::Success || before != after;
            let action = next_action(&after);
            match action.as_ref() {
                // Completion has no later step, so the persisted decision is enough.
                Some(NextAction::Complete) => observation.terminate_pipeline(None),
                Some(NextAction::Blocked { reason }) if decided => {
                    if classify_blocked_reason(reason) == BlockedReason::Unlisted {
                        eprintln!(
                            "gal pipeline: unlisted blocked reason keeps the operation open: {reason}"
                        );
                    }
                    if let Some(stop) = usage_stop_reason(action.as_ref()) {
                        observation.terminate_pipeline(Some(stop));
                    }
                }
                _ => {}
            }
            let association = observation.association();
            if let (
                Some(outcome),
                crate::commands::run_state::run_binding::RunAssociation::Bound(run),
            ) = (final_outcome(action.as_ref(), decided), association)
            {
                ended = Some((run, outcome));
            }
        }
        observation.finish(
            result,
            json!({"outcome":if result == ExitCode::Success { "accepted" } else { "refused" }}),
        );
        if let (Some((run, outcome)), Some(repo)) = (ended, worktree.as_ref()) {
            record_final_outcome(repo, &parsed.prompt, &run, outcome);
        }
    }
    result
}

/// True when the only row of a failed preflight receipt that did not pass is the failed
/// `prompt-size` row.
pub(super) fn preflight_fails_only_prompt_size(receipt: &str) -> bool {
    let mut oversized = false;
    for line in receipt.lines().filter(|line| line.starts_with("| ")) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        match (cells.get(1), cells.get(2)) {
            (Some(&"prompt-size"), Some(&"fail")) => oversized = true,
            (_, Some(&("fail" | "not-run"))) => return false,
            _ => {}
        }
    }
    oversized
}

/// The terminal outcome that a coordinator action gives the run. A resumable stop gives none.
pub(super) fn final_outcome(action: Option<&NextAction>, decided: bool) -> Option<&'static str> {
    match action {
        Some(NextAction::Complete) => Some("goal-verified"),
        _ => usage_stop_reason(action).filter(|stop| decided && *stop == "design-defect"),
    }
}

/// Saves the terminal record after the last observation, only when a handback check of the same
/// run already wrote the receipt of the same decision. Otherwise the handback check records it, so
/// the evidence cutoff never precedes that receipt. Nothing is archived or removed here.
pub(super) fn record_final_outcome(repo: &Path, prompt: &Path, run: &str, outcome: &str) {
    let ready = safe_scope(prompt)
        .ok()
        .and_then(|scope| {
            let receipt = repo
                .join(".dev/pipeline")
                .join(scope)
                .join("pipeline-handback-check.receipt.md");
            fs::read_to_string(receipt).ok()
        })
        .is_some_and(|text| {
            text.lines()
                .any(|line| line.strip_prefix("decision: ") == Some(outcome))
                && crate::commands::report_capture::handback_observed(repo, run, &text)
                    .is_ok_and(|observed| observed)
        });
    if !ready {
        println!("terminal_record: deferred to pipeline-handback-check");
        println!("run_id: {run}");
        return;
    }
    if let Err(error) =
        crate::commands::report_capture::record_pipeline_terminal(repo, prompt, run, outcome)
    {
        eprintln!("pipeline terminal record failed: {error}");
        eprintln!("run_id: {run}");
        eprintln!("retry: gal pipeline-handback-check {}", prompt.display());
        return;
    }
    let identity = crate::commands::report_capture::ArchiveIdentity::Run(run.to_owned());
    if crate::commands::report_capture::verify_run_archive(repo, &identity).is_err() {
        println!("terminal_record: saved without an evidence ZIP");
        println!(
            "retry: gal finalize-check {} --archive --boundary pipeline-terminal --run {run}",
            prompt.display()
        );
    }
}

/// What a coordinator `Blocked` reason means for the pipeline operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockedReason {
    /// Continuing needs a human or orchestrator decision. Carries the usage stop reason.
    Stops(&'static str),
    /// The flow continues on its own, so the operation stays open.
    Checkpoint,
    /// Not classified. The operation stays open.
    Unlisted,
}

/// A coordinator stop prefix maps through the shared handback table.
pub(super) fn classify_blocked_reason(reason: &str) -> BlockedReason {
    if let Some(token) = pipeline::handback::blocked_reason_stop_token(reason) {
        return if token == "format-repair" {
            BlockedReason::Checkpoint
        } else {
            BlockedReason::Stops(token)
        };
    }
    match reason {
        "retry-limit-exhausted" => BlockedReason::Stops("retry-ceiling"),
        "security-or-protected-path-finding" => BlockedReason::Stops("security-protected-path"),
        pipeline::stop_reason::PROMPT_SIZE_REASON => {
            BlockedReason::Stops(pipeline::stop_reason::PROMPT_SIZE_REASON)
        }
        "boundary-violation" | "boundary-widening-recheck-failed" => {
            BlockedReason::Stops("boundary-scope-decision")
        }
        "entry-latch-pending" | "host-checkpoint-pending" | "attempt-owner-unknown" => {
            BlockedReason::Checkpoint
        }
        _ if reason.starts_with("host-close:") => BlockedReason::Checkpoint,
        _ => BlockedReason::Unlisted,
    }
}

/// The usage stop reason of a coordinator action that terminally stops a guarded run.
pub(super) fn usage_stop_reason(action: Option<&NextAction>) -> Option<&'static str> {
    let Some(NextAction::Blocked { reason }) = action else {
        return None;
    };
    match classify_blocked_reason(reason) {
        BlockedReason::Stops(stop) => Some(stop),
        BlockedReason::Checkpoint | BlockedReason::Unlisted => None,
    }
}

/// Binds the entry decision to the exact preflight receipt bytes. The embedded text keeps this
/// version provable after a later preflight rewrites the receipt file.
pub(super) fn embed_entry_receipt(binding: &mut Value, path: &Path, receipt: &str) {
    binding["receipt_path"] = json!(path.to_string_lossy());
    binding["receipt_sha256"] = json!(digest(receipt.as_bytes()));
    binding["receipt_text"] = json!(receipt);
}

pub(super) fn guarded_pipeline_entry(
    parsed: EntryArgs,
    repair: &mut Option<crate::commands::format_repair::RepairInvocation>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
    custody: Option<&OperationCustody>,
) -> ExitCode {
    let (canonical_prompt, prompt_bytes) = match read_guarded_prompt(&parsed.prompt) {
        Ok(prompt) => prompt,
        Err(error) => return fail(error),
    };
    let mut prompt_hash = digest(&prompt_bytes);
    let worktree_canon = match pipeline::support::worktree_root::current_worktree_root()
        .and_then(fs::canonicalize)
    {
        Ok(p) => p,
        Err(e) => return fail(format!("worktree unavailable: {e}")),
    };
    let worktree = crate::commands::pipeline_execution::binding_path_text(&worktree_canon);
    let scope = match safe_scope(&canonical_prompt) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let root = worktree_canon.join(".dev/pipeline").join(&scope);
    if let Some(exit) = continuation(&parsed, &root, custody, repair, observation, false, None) {
        return exit;
    }
    let coordinator_path = root.join("coordinator.json");
    let mut prior_generation = None;
    if coordinator_path.is_file() {
        let mut existing: CoordinatorState = match read_bounded(&coordinator_path)
            .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()))
        {
            Ok(state) => state,
            Err(error) => return fail(format!("coordinator unavailable: {error}")),
        };
        if existing.profile == ContinuationProfile::CodexStopV1 {
            if let Some(exit) =
                reconcile_attempt(&root, &coordinator_path, &mut existing, custody.is_some())
            {
                return exit;
            }
            if existing.active_attempt.is_some() {
                if let Some(observation) = observation.as_mut() {
                    observation.invariant("inv-single-custody", false);
                }
                return fail("active attempt exists; refusing coordinator rebuild");
            }
            if existing
                .checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.consumed_receipt_id.is_none())
            {
                if let Some(observation) = observation.as_mut() {
                    observation.invariant("inv-allowed-edge", false);
                }
                return fail("unconsumed checkpoint exists; refusing coordinator rebuild");
            }
            prior_generation = match fs::read(&coordinator_path) {
                Ok(bytes) => Some(bytes),
                Err(error) => return fail(format!("coordinator generation unavailable: {error}")),
            };
        }
    }
    let journal = root.join("projection-journal.json");
    if journal.exists() {
        return fail("pending projection journal exists; refusing coordinator rebuild");
    }
    let control = root.join("codex-hook-grant.json");
    let plugin = match std::env::var_os("PLUGIN_DATA") {
        Some(p) => PathBuf::from(p),
        None => return fail("host-continuation-not-ready: plugin grant store unavailable"),
    };
    let activation = match consume_grant(&plugin, &control, &worktree, &prompt_hash) {
        Ok(a) => {
            if observation.is_none() {
                *observation = start_guarded_pipeline_observation(&parsed, &worktree_canon);
            }
            if let Some(observation) = observation.as_mut() {
                observation.invariant("inv-authorization-binding", true);
            }
            a
        }
        Err(e) => {
            if let Some(observation) = observation
                .as_mut()
                .filter(|_| e == "host-continuation-not-ready: grant binding mismatch or expiry")
            {
                observation.invariant("inv-authorization-binding", false);
            }
            return fail(e);
        }
    };
    let task = match parsed.task {
        Some(task) => task,
        None => {
            let prompt_text = String::from_utf8_lossy(&prompt_bytes);
            match pipeline::receipt::task_checkbox_projection(&prompt_text)
                .unchecked
                .into_iter()
                .next()
            {
                Some(task) => task,
                None => {
                    return fail("guarded entry found no unchecked task in the execution prompt");
                }
            }
        }
    };
    let mut state = CoordinatorState::new_legacy(&scope, prompt_hash.clone(), task, parsed.phase);
    if let Some(crate::commands::run_state::run_binding::RunAssociation::Bound(run)) =
        observation.as_ref().map(|observation| &observation.run)
    {
        state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
            version: 1,
            run_id: run.clone(),
            canonical_worktree: worktree.clone(),
            plan_scope: scope.clone(),
            host_session: None,
            host_window: None,
        });
    }
    state.profile = ContinuationProfile::CodexStopV1;
    state.activation_digest = Some(activation);
    let bound_executable = match std::env::current_exe().and_then(fs::canonicalize) {
        Ok(path) => path,
        Err(error) => return fail(format!("executable resolution failed: {error}")),
    };
    let binding = match coordinator_execution_binding(&scope, &worktree_canon, &bound_executable) {
        Ok(binding) => binding,
        Err(error) => return fail(error),
    };
    let entry = state.guarded_entry(binding);
    if let Some(observation) = observation.as_mut() {
        match &entry {
            Ok(_) => observation.invariant("inv-allowed-edge", true),
            Err(pipeline::coordinator::CoordinatorError::InvalidTransition(_)) => {
                observation.invariant("inv-allowed-edge", false)
            }
            _ => {}
        }
    }
    if let Err(error) = entry {
        return fail(format!("execution binding rejected: {error}"));
    }
    state.next_action = NextAction::Blocked {
        reason: "entry-latch-pending".into(),
    };
    // Every entry refusal above wrote nothing. The coordinator writes start here.
    if let Err(error) = open_resumed_operation(observation) {
        return fail(error);
    }
    let coordinator_path = root.join("coordinator.json");
    if let Some(bytes) = prior_generation {
        let generation_path = root
            .join("generations")
            .join(format!("coordinator-{}.json", digest(&bytes)));
        match fs::read(&generation_path) {
            Ok(existing) if existing == bytes => {}
            Ok(_) => return fail("coordinator generation digest collision"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Err(error) = atomic_write(&generation_path, &bytes) {
                    return fail(format!(
                        "coordinator generation preservation failed: {error}"
                    ));
                }
            }
            Err(error) => return fail(format!("coordinator generation unavailable: {error}")),
        }
    }
    let write_state = |state: &CoordinatorState| -> Result<(), String> {
        atomic_write(
            &coordinator_path,
            &serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    };
    if let Err(e) = write_state(&state) {
        return fail(format!("coordinator revision 0 persistence failed: {e}"));
    }

    let journal = root.join("projection-journal.json");
    if journal.exists() {
        if let Err(e) = crate::commands::report_capture::recover_run_journal(&journal) {
            return fail(format!("pending projection journal recovery failed: {e}"));
        }
        let recovered_prompt = match fs::read(&canonical_prompt) {
            Ok(bytes) => bytes,
            Err(e) => return fail(format!("recovered prompt unavailable: {e}")),
        };
        prompt_hash = digest(&recovered_prompt);
        state.prompt_sha256 = prompt_hash.clone();
        if let Err(e) = write_state(&state) {
            return fail(format!("recovered revision 0 persistence failed: {e}"));
        }
    }

    // Self-bootstrap evidence is intentionally checked before any gate receipt is trusted.
    let pinned = std::env::var("GAL_PINNED_EXECUTABLE_SHA256").ok();
    let current_exe = bound_executable;
    let running_hash = state
        .execution_binding
        .as_ref()
        .map(|binding| binding.executable_sha256.clone())
        .unwrap_or_default();
    let installed = std::env::var_os("GAL_INSTALLED_EXECUTABLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| current_exe.clone());
    let installed_hash = fs::read(&installed).ok().map(|b| digest(&b));
    if pinned.as_deref().is_none_or(|p| {
        !p.eq_ignore_ascii_case(&running_hash)
            || installed_hash
                .as_deref()
                .is_none_or(|h| !p.eq_ignore_ascii_case(h))
    }) {
        if let Err(e) = state
            .checkpoint("self-bootstrap".into(), CheckpointKind::TaskQuality, None)
            .and_then(|_| {
                write_state(&state).map_err(|_| {
                    pipeline::coordinator::CoordinatorError::InvalidTransition(
                        "checkpoint persistence failed",
                    )
                })
            })
        {
            return fail(format!("self-bootstrap checkpoint failed: {e}"));
        }
        println!(
            "gal pipeline: checkpoint=self-bootstrap revision={}",
            state.revision
        );
        return ExitCode::Success;
    }

    let segment = digest(
        format!(
            "{}:{}:{}",
            state.revision,
            prompt_hash,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
        .as_bytes(),
    );
    let receipt_path = root.join(format!("entry-preflight-{segment}.receipt.md"));
    let before_snapshot = match repo_snapshot(&worktree) {
        Ok(v) => v,
        Err(e) => return fail(format!("entry binding unavailable: {e}")),
    };
    let before = SystemTime::now();
    let preflight_args = vec![
        "pipeline-preflight".into(),
        canonical_prompt.to_string_lossy().into_owned(),
        "--receipt".into(),
        receipt_path.to_string_lossy().into_owned(),
    ];
    let preflight = crate::commands::pipeline_preflight::cmd_pipeline_preflight_observed(
        &preflight_args,
        observation
            .as_ref()
            .map(|observation| observation.association()),
    );
    if preflight != ExitCode::Success {
        return fail("entry-preflight-failed");
    }
    let receipt = match fs::read_to_string(&receipt_path) {
        Ok(s) => s,
        Err(e) => return fail(format!("entry-preflight-receipt-unavailable: {e}")),
    };
    if let Some(run) = receipt
        .lines()
        .find_map(|line| line.strip_prefix("run_id: "))
    {
        state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
            version: 1,
            run_id: run.into(),
            canonical_worktree: worktree.clone(),
            plan_scope: scope.clone(),
            host_session: None,
            host_window: None,
        });
    }
    let modified = fs::metadata(&receipt_path).and_then(|m| m.modified()).ok();
    if modified.is_none_or(|m| m + Duration::from_secs(2) < before)
        || !receipt.lines().any(|l| l.trim() == "overall: pass")
    {
        return fail("entry-preflight-receipt-stale-or-not-pass");
    }
    let after_prompt = match fs::read(&canonical_prompt) {
        Ok(b) => digest(&b),
        Err(e) => return fail(format!("prompt changed or unreadable after preflight: {e}")),
    };
    if after_prompt != prompt_hash {
        return fail("entry-preflight-prompt-binding-changed");
    }
    let after_snapshot = match repo_snapshot(&worktree) {
        Ok(v) => v,
        Err(e) => return fail(format!("entry-preflight-binding-unavailable: {e}")),
    };
    if before_snapshot != after_snapshot {
        return fail("entry-preflight-worktree-binding-changed");
    }
    let mut binding = json!({"prompt_sha256":prompt_hash,"worktree":worktree,"head":after_snapshot.0,"dirty_diff_sha256":after_snapshot.1,"executable_sha256":running_hash,"installed_executable_sha256":installed_hash});
    embed_entry_receipt(&mut binding, &receipt_path, &receipt);
    if let Err(e) = atomic_write(
        &root.join("entry-binding.json"),
        &serde_json::to_vec_pretty(&binding).unwrap_or_default(),
    ) {
        return fail(format!("entry binding persistence failed: {e}"));
    }
    if let Ok(pin) = crate::commands::run_state::preflight_pin::read_pin(&canonical_prompt) {
        if pin.dispatch_mode == pipeline::preflight_pin::DispatchMode::HostSubagent {
            state.pinned_mode = Some("host-subagent".into());
            state.pinned_host = pin.host;
        }
    }
    let commit = Some(after_snapshot.0);
    let checkpoint = state.checkpoint(
        "task-quality-entry".into(),
        CheckpointKind::TaskQuality,
        commit,
    );
    if let Some(observation) = observation.as_mut() {
        match &checkpoint {
            Ok(_) => observation.invariant("inv-allowed-edge", true),
            Err(pipeline::coordinator::CoordinatorError::InvalidTransition(_)) => {
                observation.invariant("inv-allowed-edge", false)
            }
            Err(pipeline::coordinator::CoordinatorError::DesignStopActive) => {
                observation.invariant("inv-terminal-quiescence", false)
            }
            _ => {}
        }
    }
    if let Err(e) = checkpoint {
        return fail(format!("task-quality checkpoint failed: {e}"));
    }
    state.next_action = NextAction::AwaitOrchestrator {
        checkpoint_id: "task-quality-entry".into(),
    };
    if let Err(e) = write_state(&state) {
        return fail(format!("task-quality checkpoint persistence failed: {e}"));
    }
    println!(
        "gal pipeline: checkpoint=task-quality-entry revision={}",
        state.revision
    );
    ExitCode::Success
}

#[cfg(test)]
pub(in crate::commands) fn recovery_fixture_request_digest(
    root: &Path,
    evidence: &str,
    attempt: &str,
    task: &str,
) -> String {
    let binding = read_recovery_investigation_in(
        root,
        Path::new("fixture.prompt.md"),
        evidence,
        attempt,
        "test",
        Some(task),
    )
    .unwrap();
    digest(&serde_json::to_vec(&binding.request).unwrap())
}

#[cfg(test)]
pub(in crate::commands) fn verify_recovery_fixture(
    root: &Path,
    evidence: &str,
    attempt: &str,
    task: &str,
) {
    let prompt = root.join(".dev/plans/fixture.prompt.md");
    let binding =
        read_recovery_investigation_in(root, &prompt, evidence, attempt, "test", Some(task))
            .unwrap();
    let args = EntryArgs {
        prompt: prompt.into(),
        phase: "test".into(),
        task: Some(task.into()),
        action: ContinuationAction::RecoverOperation,
        host_resume: None,
        recovery: Some(binding),
        phase_supplied: true,
        route_binding: None,
    };
    continuation(
        &args,
        &root.join(".dev/pipeline/fixture"),
        None,
        &mut None,
        &mut None,
        false,
        None,
    )
    .unwrap();
}
