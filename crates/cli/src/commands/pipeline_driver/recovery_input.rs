use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContinuationAction {
    Entry,
    Status,
    SubmitCheckpointReceipt,
    Resume,
    ResumeHost,
    RecoverOperation,
}

/// Reuse the guarded-entry parser to identify only a new Entry action.
pub(crate) fn fresh_entry_prompt(args: &[String]) -> Option<PathBuf> {
    let parsed = parse(args).ok()?;
    is_fresh_entry(&parsed).then_some(parsed.prompt)
}

pub(super) fn is_fresh_entry(parsed: &EntryArgs) -> bool {
    parsed.action == ContinuationAction::Entry
        && !parsed.phase_supplied
        && parsed.task.is_none()
        && crate::commands::run_state::plan_input::resolve_pipeline_input(&parsed.prompt)
            == crate::commands::run_state::plan_input::PipelineInput::Prompt
        && !crate::commands::pipeline_preflight::preflight_pin_exists(&parsed.prompt)
}

/// Hold entry custody while checking durable coordinator state and recovering
/// the linked worktree. This runs before coordinator creation and executable binding.
pub(crate) fn recover_entry_worktree(prompt: &Path, worktree: &Path) -> Result<bool, String> {
    let worktree = fs::canonicalize(worktree)
        .map_err(|error| format!("worktree unavailable for recovery: {error}"))?;
    // Recovery is only for linked Git worktrees. Ordinary repositories and
    // non-Git directories retain the established entry behavior.
    let git_path = |argument: &str| -> Option<PathBuf> {
        let output = std::process::Command::new("git")
            .current_dir(&worktree)
            .args(["rev-parse", argument])
            .output()
            .ok()?;
        output.status.success().then(|| {
            let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            fs::canonicalize(if path.is_absolute() {
                path
            } else {
                worktree.join(path)
            })
            .ok()
        })?
    };
    let (Some(git_dir), Some(common_dir)) =
        (git_path("--absolute-git-dir"), git_path("--git-common-dir"))
    else {
        return Ok(false);
    };
    if git_dir == common_dir {
        return Ok(false);
    }
    let prompt = if prompt.exists() {
        fs::canonicalize(prompt)
            .map_err(|error| format!("entry prompt unavailable for recovery: {error}"))?
    } else if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        worktree.join(prompt)
    };
    let prompt = if prompt.exists() {
        fs::canonicalize(&prompt)
            .map_err(|error| format!("entry prompt unavailable for recovery: {error}"))?
    } else {
        let mut ancestor = prompt.as_path();
        let mut suffix = Vec::new();
        while !ancestor.exists() {
            suffix.push(
                ancestor
                    .file_name()
                    .ok_or("entry prompt has no existing parent")?
                    .to_os_string(),
            );
            ancestor = ancestor
                .parent()
                .ok_or("entry prompt has no existing parent")?;
        }
        let canonical_parent = fs::canonicalize(ancestor)
            .map_err(|error| format!("cannot resolve entry prompt parent: {error}"))?;
        if !canonical_parent.starts_with(&worktree) {
            return Err("entry prompt parent resolves outside the linked worktree".into());
        }
        suffix
            .into_iter()
            .rev()
            .fold(canonical_parent, |path, part| path.join(part))
    };
    if !prompt.starts_with(&worktree)
        || prompt
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("entry prompt is outside the linked worktree".into());
    }
    let scope = safe_scope(&prompt)?;
    let root = worktree.join(".dev/pipeline").join(scope);
    let _custody = OperationCustody::acquire(
        &worktree,
        root.file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid scope")?,
    )?;
    let journal = root.join("projection-journal.json");
    if root.exists() && journal.exists() {
        return Err("pending projection journal exists; refusing worktree recovery".into());
    }
    if root.join(".coordinator-revision-lock").exists() {
        return Err("retained coordinator lock exists; refusing worktree recovery".into());
    }
    if root.join("coordinator.json").is_file() {
        let state: CoordinatorState = read_bounded(&root.join("coordinator.json"))
            .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()))
            .map_err(|error| {
                format!("coordinator unavailable; refusing worktree recovery: {error}")
            })?;
        if state.active_attempt.is_some() {
            return Ok(false);
        }
        if state
            .checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.consumed_receipt_id.is_none())
        {
            return Ok(false);
        }
    }
    fs::create_dir_all(&root).map_err(|error| format!("cannot prepare entry custody: {error}"))?;
    let lock = EntryLock::acquire(root.join(".coordinator-revision-lock"))
        .map_err(|_| "retained coordinator lock exists; refusing worktree recovery".to_string())?;
    let result = crate::commands::format_repair::recover_primary_tip(&worktree, &prompt);
    drop(lock);
    result
}

#[derive(Debug, Clone)]
pub(super) struct RecoveryBinding {
    pub(super) request: OperationRecoveryRequest,
    pub(super) recovery_evidence: PathBuf,
}

pub(super) fn ensure_successor_attempt_unused(
    operation_dir: &Path,
    attempt: &str,
) -> Result<(), String> {
    match fs::symlink_metadata(operation_dir.join(attempt)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err("recovery successor attempt already exists".into()),
        Err(error) => Err(format!("recovery successor attempt unavailable: {error}")),
    }
}

#[derive(Debug, Clone)]
pub(super) struct EntryArgs {
    pub(super) prompt: PathBuf,
    pub(super) phase: String,
    pub(super) task: Option<String>,
    pub(super) action: ContinuationAction,
    pub(super) host_resume: Option<ResumeHostSubagent>,
    pub(super) recovery: Option<RecoveryBinding>,
    pub(super) phase_supplied: bool,
    pub(super) route_binding: Option<dispatch::cli::RoutedRouteBinding>,
}

pub(super) fn recovery_path(root: &Path, value: &str) -> Result<PathBuf, String> {
    use std::path::Component;
    let path = Path::new(value);
    if value.is_empty()
        || value
            .split(['/', '\\'])
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!(
            "recovery path must be repo-relative without parent segments: {value}"
        ));
    }
    let mut component_path = root.to_path_buf();
    for component in path.components() {
        component_path.push(component.as_os_str());
        let metadata = fs::symlink_metadata(&component_path)
            .map_err(|e| format!("recovery path unavailable {value}: {e}"))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("recovery path contains a symbolic link: {value}"));
        }
    }
    let resolved = fs::canonicalize(root.join(path))
        .map_err(|e| format!("recovery path unavailable {value}: {e}"))?;
    if !resolved.starts_with(root) {
        return Err(format!("recovery path resolves outside worktree: {value}"));
    }
    Ok(path.to_path_buf())
}

pub(super) fn read_recovery_investigation(
    prompt: &Path,
    evidence: &str,
    attempt: &str,
    phase: &str,
    task: Option<&str>,
) -> Result<RecoveryBinding, String> {
    let root = pipeline::support::worktree_root::current_worktree_root()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("worktree unavailable: {e}"))?;
    read_recovery_investigation_in(&root, prompt, evidence, attempt, phase, task)
}

pub(super) fn read_recovery_investigation_in(
    root: &Path,
    prompt: &Path,
    evidence: &str,
    attempt: &str,
    phase: &str,
    task: Option<&str>,
) -> Result<RecoveryBinding, String> {
    let scope = safe_scope(prompt)?;
    let state_path = root
        .join(".dev/pipeline")
        .join(&scope)
        .join("coordinator.json");
    let state: CoordinatorState = read_bounded(&state_path)
        .map_err(|e| format!("recovery coordinator unavailable: {e}"))
        .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))?;
    // The guarded fix runs under the coordinator phase `fix`. Its recovery
    // request names the dispatch phase `implement`.
    let phase_matches = state.phase == phase || (phase == "implement" && state.phase == "fix");
    if state.plan_scope != scope || !phase_matches || task.is_some_and(|t| t != state.task_id) {
        return Err("recovery request binding mismatch".into());
    }
    let component = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if ![scope.as_str(), state.task_id.as_str(), attempt]
        .iter()
        .all(|s| component(s))
    {
        return Err("invalid recovery path component".into());
    }
    let expected = PathBuf::from(".dev/pipeline")
        .join(&scope)
        .join(&state.task_id)
        .join("recovery")
        .join(format!("{attempt}.json"));
    if evidence.replace('\\', "/") != expected.to_string_lossy().replace('\\', "/") {
        return Err("investigation path does not match request".into());
    }
    let evidence_path = recovery_path(root, evidence)?;
    let bytes = fs::read(root.join(&evidence_path))
        .map_err(|e| format!("investigation unavailable: {e}"))?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err("investigation exceeds size limit".into());
    }
    let value = test_engine::operation_record::operation_parse_json(&bytes)
        .map_err(|e| format!("invalid investigation: {e}"))?;
    test_engine::operation_record::operation_fields(
        &value,
        &[
            "schema_version",
            "record_kind",
            "predecessor_attempt_id",
            "expected_revision",
            "operation_key",
            "binding_digest",
            "reason",
            "refs",
        ],
    )?;
    if value["schema_version"].as_u64() != Some(1) || value["record_kind"] != "investigation_v1" {
        return Err("invalid investigation schema version".into());
    }
    if value["reason"].as_str().is_none_or(|s| s.trim().is_empty()) {
        return Err("investigation reason is empty".into());
    }
    let refs = value["refs"]
        .as_array()
        .filter(|refs| !refs.is_empty())
        .ok_or("invalid runtime evidence refs")?;
    if value["predecessor_attempt_id"].as_str() != Some(attempt) {
        return Err("recovery predecessor mismatch".into());
    }
    let key = value["operation_key"]
        .as_str()
        .filter(|s| component(s))
        .ok_or("invalid operation key")?;
    let expected_revision = value["expected_revision"]
        .as_u64()
        .ok_or("invalid revision")?;
    let binding_digest = value["binding_digest"]
        .as_str()
        .ok_or("invalid binding digest")?;
    let runtime = PathBuf::from(".dev/pipeline")
        .join(&scope)
        .join(&state.task_id)
        .join("operations")
        .join(key)
        .join(attempt);
    for item in refs {
        test_engine::operation_record::operation_fields(item, &["kind", "path", "sha256"])?;
        let name = match item["kind"].as_str() {
            Some("claim") => "claim.json",
            Some("started") => "started.json",
            Some("result") => "result.json",
            Some("terminal") => "terminal.json",
            Some("stdout") => "stdout.out",
            Some("stderr") => "stderr.out",
            _ => return Err("invalid runtime evidence kind".into()),
        };
        let path = item["path"]
            .as_str()
            .ok_or("invalid runtime evidence path")?;
        let hash = item["sha256"]
            .as_str()
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or("invalid runtime evidence sha256")?;
        let parsed = recovery_path(root, path)?;
        if path.replace('\\', "/") != runtime.join(name).to_string_lossy().replace('\\', "/")
            || digest(&fs::read(root.join(&parsed)).map_err(|e| e.to_string())?) != hash
        {
            return Err(format!("runtime evidence ref mismatch: {path}"));
        }
    }
    let claim_path = runtime.join("claim.json");
    recovery_path(root, claim_path.to_str().ok_or("invalid claim path")?)?;
    let claim = test_engine::operation_record::parse_operation_claim(
        &fs::read(root.join(claim_path)).map_err(|e| e.to_string())?,
    )?;
    let derived = test_engine::operation_record::operation_key(&claim["binding"])?;
    if claim["operation_key"].as_str() != Some(key)
        || derived != key
        || binding_digest != derived
        || claim["attempt_id"].as_str() != Some(attempt)
    {
        return Err("investigation claim binding mismatch".into());
    }
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("current commit unavailable".into());
    }
    let request = OperationRecoveryRequest {
        expected_revision,
        operation: match phase {
            "test" => RecoveryOperationKind::Regression,
            "implement" => RecoveryOperationKind::Fix,
            _ => return Err("invalid recovery phase".into()),
        },
        plan_scope: scope,
        run_id: state
            .accounting_run_id()
            .ok_or("accounting run unavailable")?
            .into(),
        task_id: state.task_id.clone(),
        phase: state.phase.clone(),
        predecessor_attempt_id: attempt.into(),
        operation_key: key.into(),
        prompt_sha256: state.prompt_sha256.clone(),
        execution_binding_sha256: state
            .execution_binding
            .as_ref()
            .ok_or("execution binding unavailable")?
            .digest()
            .map_err(|e| e.to_string())?,
        commit: String::from_utf8(output.stdout)
            .map_err(|e| e.to_string())?
            .trim()
            .into(),
        recovery_evidence_sha256: digest(&bytes),
    };
    Ok(RecoveryBinding {
        request,
        recovery_evidence: evidence_path,
    })
}

pub(super) fn parse(args: &[String]) -> Result<EntryArgs, String> {
    let mut prompt = None;
    let mut phase = "implement".to_string();
    let mut phase_supplied = false;
    let mut phase_option_supplied = false;
    let mut task = None;
    let mut action = None;
    let mut host_resume = None;
    let mut recovery = None;
    let mut task_supplied = false;
    let mut route_args = Vec::new();
    let mut recover_attempt: Option<String> = None;
    let mut recovery_evidence: Option<String> = None;
    let mut fix = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--require-codex-stop-v1" => {}
            "--status" | "--submit-checkpoint-receipt" | "--resume" => {
                if action.is_some() {
                    return Err("ambiguous guarded continuation action".into());
                }
                action = Some(match args[i].as_str() {
                    "--status" => ContinuationAction::Status,
                    "--submit-checkpoint-receipt" => ContinuationAction::SubmitCheckpointReceipt,
                    _ => ContinuationAction::Resume,
                });
            }
            "--phase" | "--task" => {
                let key = args[i].as_str();
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| format!("{key} requires a value"))?
                    .clone();
                if key == "--phase" {
                    phase = value;
                    phase_supplied = true;
                    phase_option_supplied = true;
                } else {
                    task = Some(value);
                    task_supplied = true;
                }
            }
            "--fix" => {
                if fix {
                    return Err("repeated --fix".into());
                }
                fix = true;
            }
            "--recover-attempt" | "--recovery-evidence" => {
                let key = args[i].clone();
                i += 1;
                let value = args
                    .get(i)
                    .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| format!("{key} requires a non-empty value"))?
                    .clone();
                let slot = if key == "--recover-attempt" {
                    &mut recover_attempt
                } else {
                    &mut recovery_evidence
                };
                if slot.replace(value).is_some() {
                    return Err(format!("repeated {key}"));
                }
            }
            "--executor" | "--model" | "--effort" => {
                route_args.push(args[i].clone());
                i += 1;
                route_args.push(
                    args.get(i)
                        .ok_or_else(|| format!("{} requires a value", args[i - 1]))?
                        .clone(),
                );
            }
            v if v.starts_with('{') => {
                if action.is_some() {
                    return Err("ambiguous guarded continuation action".into());
                }
                let value: Value = serde_json::from_str(v)
                    .map_err(|e| format!("invalid guarded continuation action: {e}"))?;
                let kind = value
                    .get("kind")
                    .and_then(Value::as_str)
                    .ok_or("guarded continuation action requires a kind")?;
                let binding = value
                    .get("binding")
                    .and_then(Value::as_object)
                    .ok_or("guarded continuation action requires a binding object")?;
                match kind {
                    "start_task" | "resume_task" | "retry_task" => {
                        task = binding
                            .get("task_id")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .map(str::to_string);
                        phase = binding
                            .get("phase")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .ok_or("guarded task action requires task and phase")?
                            .to_string();
                        phase_supplied = true;
                        if task.is_none() {
                            return Err("guarded task action requires task and phase".into());
                        }
                        action = Some(ContinuationAction::Resume);
                    }
                    "resume_host_subagent" => {
                        host_resume = Some(
                            serde_json::from_value(Value::Object(binding.clone()))
                                .map_err(|e| format!("invalid host resume binding: {e}"))?,
                        );
                        action = Some(ContinuationAction::ResumeHost);
                    }
                    "await_orchestrator" => {
                        if binding
                            .get("checkpoint_id")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty)
                        {
                            return Err("guarded checkpoint action requires checkpoint id".into());
                        }
                        action = Some(ContinuationAction::SubmitCheckpointReceipt);
                    }
                    "complete" | "blocked" => action = Some(ContinuationAction::Status),
                    "recover_operation" => {
                        if phase_supplied || task_supplied {
                            return Err(
                                "recovery action cannot be mixed with task or phase options".into(),
                            );
                        }
                        let parsed =
                            test_engine::operation_record::operation_parse_json(v.as_bytes())?;
                        test_engine::operation_record::operation_fields(
                            &parsed,
                            &["kind", "binding"],
                        )?;
                        let binding = &parsed["binding"];
                        test_engine::operation_record::operation_fields(
                            binding,
                            &["request", "recovery_evidence"],
                        )?;
                        let request: OperationRecoveryRequest =
                            serde_json::from_value(binding["request"].clone())
                                .map_err(|e| format!("invalid recovery request: {e}"))?;
                        let evidence = binding["recovery_evidence"]
                            .as_str()
                            .ok_or("invalid recovery evidence path")?;
                        task = Some(request.task_id.clone());
                        phase = request.phase.clone();
                        phase_supplied = true;
                        recovery = Some(RecoveryBinding {
                            request,
                            recovery_evidence: evidence.into(),
                        });
                        action = Some(ContinuationAction::RecoverOperation);
                    }
                    "recover_attempt" => {
                        return Err("recover-attempt requires a task and phase".into());
                    }
                    _ => return Err(format!("unknown guarded continuation kind '{kind}'")),
                }
            }
            v if v.starts_with("--") => return Err(format!("unknown guarded option '{v}'")),
            v => {
                if prompt.replace(PathBuf::from(v)).is_some() {
                    return Err("unexpected extra prompt path".into());
                }
            }
        }
        i += 1;
    }
    let prompt = prompt.ok_or("guarded pipeline requires an execution prompt path")?;
    if !matches!(
        phase.as_str(),
        "implement" | "test" | "audit" | "fix" | "converge"
    ) {
        return Err(format!("unsupported guarded phase '{phase}'"));
    }
    if recover_attempt.is_some() || recovery_evidence.is_some() {
        let attempt =
            recover_attempt.ok_or("--recover-attempt and --recovery-evidence must be paired")?;
        let evidence =
            recovery_evidence.ok_or("--recover-attempt and --recovery-evidence must be paired")?;
        if action.is_some() || !route_args.is_empty() {
            return Err("recovery cannot be mixed with other actions or route overrides".into());
        }
        if !(phase == "test" && !fix || phase == "implement" && fix) {
            return Err("recovery requires test or implement with --fix".into());
        }
        let binding =
            read_recovery_investigation(&prompt, &evidence, &attempt, &phase, task.as_deref())?;
        task = Some(binding.request.task_id.clone());
        phase = binding.request.phase.clone();
        phase_supplied = true;
        recovery = Some(binding);
        action = Some(ContinuationAction::RecoverOperation);
        task_supplied = false;
        phase_option_supplied = false;
    } else if fix {
        return Err("--fix requires a recovery request in guarded mode".into());
    }
    let action = action.unwrap_or(ContinuationAction::Entry);
    if action == ContinuationAction::RecoverOperation && (task_supplied || phase_option_supplied) {
        return Err("recovery action cannot be mixed with task or phase options".into());
    }
    let route_binding = if route_args.is_empty() {
        None
    } else {
        let (request, consumed) = dispatch::cli::parse_one_shot_route_options(&route_args)
            .map_err(|error| error.to_string())?;
        if consumed != route_args.len() || request.executor.is_none() {
            return Err("guarded pipeline one-shot routing requires --executor".into());
        }
        match dispatch::routing::resolve_one_shot_route(
            &request,
            &dispatch::routing::load_routing_default(),
            None,
        )
        .map_err(|error| error.to_string())?
        {
            dispatch::cli::ResolvedOneShotRoute::Routed(binding) => Some(binding),
            dispatch::cli::ResolvedOneShotRoute::Host(_) => unreachable!(),
        }
    };
    if action != ContinuationAction::Entry && route_binding.is_some() {
        return Err("one-shot route options apply only to a new pipeline entry".into());
    }
    if action == ContinuationAction::Resume && (task.is_none() || !phase_supplied) {
        return Err("guarded resume requires --task and --phase".into());
    }
    Ok(EntryArgs {
        prompt,
        phase,
        task,
        action,
        host_resume,
        recovery,
        phase_supplied,
        route_binding,
    })
}
