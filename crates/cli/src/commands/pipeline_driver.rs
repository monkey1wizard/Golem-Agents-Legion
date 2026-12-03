//! Guarded Codex pipeline entry and preflight latch.

use dispatch::dispatch::{TerminalState, WorktreeObservation, WorktreeObservationStatus};
use gal_engine::ExitCode;
use pipeline::coordinator::{
    AttemptOwnership, CheckpointKind, CheckpointReceipt, ContinuationProfile, CoordinatorState,
    ExecutionBinding, NextAction, OperationRecoveryFacts, OperationRecoveryRequest,
    OwnerObservation, RecoveryOperationKind, ResumeHostSubagent,
};
use pipeline::task_spec::{
    audit_verdict, test_verdict, PIPELINE_CRITERION_RESULT_KEYS, PIPELINE_EVIDENCE_KEYS,
    PIPELINE_FINDING_KEYS, PIPELINE_GATE_KEYS,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_RECORD: u64 = 64 * 1024;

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

fn is_fresh_entry(parsed: &EntryArgs) -> bool {
    parsed.action == ContinuationAction::Entry
        && !parsed.phase_supplied
        && parsed.task.is_none()
        && super::dispatch::resolve_pipeline_input(&parsed.prompt)
            == super::dispatch::PipelineInput::Prompt
        && !super::pipeline_preflight::preflight_pin_exists(&parsed.prompt)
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
    let result = super::format_repair::recover_primary_tip(&worktree, &prompt);
    drop(lock);
    result
}

#[derive(Debug, Clone)]
struct RecoveryBinding {
    request: OperationRecoveryRequest,
    recovery_evidence: PathBuf,
}

fn ensure_successor_attempt_unused(operation_dir: &Path, attempt: &str) -> Result<(), String> {
    match fs::symlink_metadata(operation_dir.join(attempt)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err("recovery successor attempt already exists".into()),
        Err(error) => Err(format!("recovery successor attempt unavailable: {error}")),
    }
}

#[derive(Debug, Clone)]
struct EntryArgs {
    prompt: PathBuf,
    phase: String,
    task: Option<String>,
    action: ContinuationAction,
    host_resume: Option<ResumeHostSubagent>,
    recovery: Option<RecoveryBinding>,
    phase_supplied: bool,
    route_binding: Option<dispatch::cli::RoutedRouteBinding>,
}

fn recovery_path(root: &Path, value: &str) -> Result<PathBuf, String> {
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

fn read_recovery_investigation(
    prompt: &Path,
    evidence: &str,
    attempt: &str,
    phase: &str,
    task: Option<&str>,
) -> Result<RecoveryBinding, String> {
    let root = super::pipeline_execution::current_worktree_root()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("worktree unavailable: {e}"))?;
    read_recovery_investigation_in(&root, prompt, evidence, attempt, phase, task)
}

fn read_recovery_investigation_in(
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
    let value = super::dispatch::operation_parse_json(&bytes)
        .map_err(|e| format!("invalid investigation: {e}"))?;
    super::dispatch::operation_fields(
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
        super::dispatch::operation_fields(item, &["kind", "path", "sha256"])?;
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
    let claim = super::dispatch::parse_operation_claim(
        &fs::read(root.join(claim_path)).map_err(|e| e.to_string())?,
    )?;
    let derived = super::dispatch::operation_key(&claim["binding"])?;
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

fn parse(args: &[String]) -> Result<EntryArgs, String> {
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
                        let parsed = super::dispatch::operation_parse_json(v.as_bytes())?;
                        super::dispatch::operation_fields(&parsed, &["kind", "binding"])?;
                        let binding = &parsed["binding"];
                        super::dispatch::operation_fields(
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

/// Opens the operation for a run that continues after a terminal stop. Callers invoke it after
/// their refusal checks and before their coordinator writes. Resume opens it through its own
/// preflight.
fn open_resumed_operation(
    observation: &mut Option<super::report_capture::PipelineObservation>,
) -> Result<(), String> {
    observation.as_mut().map_or(Ok(()), |observation| {
        observation.resume_pipeline_operation().map_err(|error| {
            format!("pipeline operation unavailable after a terminal stop: {error}")
        })
    })
}

fn continuation(
    args: &EntryArgs,
    root: &Path,
    custody: Option<&OperationCustody>,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    observation: &mut Option<super::report_capture::PipelineObservation>,
    recovered_regressions: bool,
    fix_successor: Option<&super::dispatch::RecoverySuccessor>,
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
        ContinuationAction::SubmitCheckpointReceipt => {
            let receipt_path = root.join("orchestrator-receipt.json");
            if !receipt_path.is_file() {
                return Some(fail("checkpoint receipt missing or invalid"));
            }
            let lock_path = root.join(".coordinator-revision-lock");
            let _lock = match EntryLock::acquire(lock_path) {
                Ok(lock) => lock,
                Err(error) => {
                    return Some(fail(format!(
                        "coordinator revision lock unavailable: {error}"
                    )));
                }
            };
            let journal = root.join("projection-journal.json");
            if journal.exists() {
                if let Err(error) = super::report_capture::recover_run_journal(&journal) {
                    return Some(fail(format!(
                        "pending projection journal recovery failed: {error}"
                    )));
                }
            }
            state = match read_bounded(&path)
                .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
            {
                Ok(value) => value,
                Err(error) => {
                    return Some(fail(format!(
                        "coordinator unavailable after recovery: {error}"
                    )));
                }
            };
            let receipt_bytes = match fs::read(&receipt_path)
                .ok()
                .filter(|b| b.len() as u64 <= MAX_RECORD)
            {
                Some(bytes) => bytes,
                None => return Some(fail("checkpoint receipt missing or invalid")),
            };
            let receipt: CheckpointReceipt = match serde_json::from_slice(&receipt_bytes) {
                Ok(value) => value,
                Err(_) => return Some(fail("checkpoint receipt missing or invalid")),
            };
            let head = std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output();
            let head = match head {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
                _ => return Some(fail("checkpoint receipt HEAD unavailable")),
            };
            let outcome = match state.checkpoint.as_ref().map(|c| c.kind) {
                Some(CheckpointKind::TaskQuality) => {
                    submit_task_quality(&mut state, root, receipt, &head)
                }
                Some(CheckpointKind::BoundaryWidening) => submit_boundary_widening(
                    custody.expect("writing entry holds operation custody"),
                    &mut state,
                    root,
                    receipt,
                    &head,
                ),
                Some(CheckpointKind::DocumentationVerification) => {
                    super::documentation_verification::submit_checkpoint(
                        custody.expect("writing entry holds operation custody"),
                        &mut state,
                        root,
                        receipt,
                        &receipt_bytes,
                        &head,
                    )
                }
                Some(CheckpointKind::GoalBackward) => Err(
                    "goal-backward checkpoint receipts are consumed by pipeline-handback-check"
                        .into(),
                ),
                _ => Err("checkpoint receipt task-quality or commit binding mismatch".into()),
            };
            if let Err(error) = outcome {
                return Some(fail(error));
            }
            if let Err(error) = open_resumed_operation(observation) {
                return Some(fail(error));
            }
            if let Err(error) = atomic_write(
                &path,
                &serde_json::to_vec_pretty(&state).unwrap_or_default(),
            ) {
                return Some(fail(error.to_string()));
            }
            if let Err(error) = fs::remove_file(receipt_path) {
                return Some(fail(format!("checkpoint receipt removal failed: {error}")));
            }
            println!("{}", state.bounded_status());
            Some(ExitCode::Success)
        }
        ContinuationAction::RecoverOperation => {
            let binding = args.recovery.as_ref().expect("recovery binding");
            if let Err(error) = require_supported_recovery_contract(args) {
                return Some(fail(error));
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
                return Some(fail("invalid recovery path component"));
            }
            let directory = root
                .join(&binding.request.task_id)
                .join("operations")
                .join(&binding.request.operation_key)
                .join(&binding.request.predecessor_attempt_id);
            let initial_claim = match fs::read(directory.join("claim.json"))
                .map_err(|e| e.to_string())
                .and_then(|bytes| super::dispatch::parse_operation_claim(&bytes))
            {
                Ok(claim) => claim,
                Err(error) => return Some(fail(error)),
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
                _ => return Some(fail("invalid recovery lineage")),
            };
            let operation_dir = directory.parent().unwrap();
            let original_claim = match fs::read(operation_dir.join(lineage).join("claim.json"))
                .map_err(|e| e.to_string())
                .and_then(|bytes| super::dispatch::parse_operation_claim(&bytes))
            {
                Ok(claim) => claim,
                Err(error) => return Some(fail(error)),
            };
            if original_claim["attempt_id"] != lineage
                || original_claim["original_lineage_id"] != lineage
                || !original_claim["predecessor_attempt_id"].is_null()
            {
                return Some(fail("recovery original lineage mismatch"));
            }
            let successor = operation_dir
                .join("lineages")
                .join(lineage)
                .join("successor.json");
            match fs::symlink_metadata(&successor) {
                Ok(_) => return Some(fail("recovery successor already exists")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Some(fail(format!("recovery successor unavailable: {error}")))
                }
            }
            if initial_claim["attempt_id"] != lineage {
                return Some(fail("recovery successor already exists"));
            }
            if let Err(error) = super::dispatch::verify_recovery_binding(
                &directory,
                &binding.request,
                &state.active_attempt,
            ) {
                return Some(fail(error));
            }
            let claim = match fs::read(directory.join("claim.json"))
                .map_err(|e| e.to_string())
                .and_then(|bytes| super::dispatch::operation_parse_json(&bytes))
            {
                Ok(claim) => claim,
                Err(error) => return Some(fail(error)),
            };
            let owner_alive = recovery_owner_alive(&claim["owner"]);
            let fact = match super::dispatch::classify_recovery_terminal(&directory, owner_alive) {
                Ok(fact) => fact,
                Err(error) => return Some(fail(error)),
            };
            let worktree = match root.parent().and_then(Path::parent).and_then(Path::parent) {
                Some(path) => path,
                None => return Some(fail("recovery worktree unavailable")),
            };
            let evidence = match fs::read(worktree.join(&binding.recovery_evidence)) {
                Ok(bytes) if bytes.len() as u64 <= MAX_RECORD => bytes,
                _ => return Some(fail("recovery evidence unavailable")),
            };
            let record = &claim["binding"];
            let observed = OperationRecoveryRequest {
                expected_revision: state.revision,
                operation: match record["authority"]["kind"].as_str() {
                    Some("regression") => RecoveryOperationKind::Regression,
                    Some("fix") => RecoveryOperationKind::Fix,
                    _ => return Some(fail("invalid recovery operation")),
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
                    _ => return Some(fail("current commit unavailable")),
                },
                recovery_evidence_sha256: digest(&evidence),
            };
            if observed != binding.request {
                return Some(fail("recovery observed binding mismatch"));
            }
            let fix_recovery = observed.operation == RecoveryOperationKind::Fix;
            if fix_recovery {
                let prompt =
                    PathBuf::from(record["canonical_prompt_path"].as_str().unwrap_or_default());
                let expected_prompt = worktree
                    .join(".dev/plans")
                    .join(format!("{}.prompt.md", state.plan_scope));
                if fs::canonicalize(&expected_prompt).ok() != fs::canonicalize(&prompt).ok() {
                    return Some(fail("recovery fix prompt path mismatch"));
                }
                let phase = match state.active_attempt.as_ref() {
                    Some(attempt) => attempt.phase.clone(),
                    None => return Some(fail("recovery driver attempt unavailable")),
                };
                let current = match super::dispatch::recompute_fix_binding(
                    worktree,
                    &prompt,
                    &binding.request.task_id,
                    &phase,
                ) {
                    Ok(current) => current,
                    Err(error) => {
                        return Some(fail(format!("recovery fix binding unavailable: {error}")))
                    }
                };
                if &current != record {
                    let field = if current["authority"] != record["authority"] {
                        "authority"
                    } else if current["baseline_sha256"] != record["baseline_sha256"] {
                        "baseline"
                    } else {
                        "binding"
                    };
                    return Some(fail(format!(
                        "recovery fix {field} differs from the predecessor operation"
                    )));
                }
            }
            let lineage = claim["original_lineage_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let successor_exists = false;
            let mut driver_attempt: Option<pipeline::coordinator::ActiveAttempt> =
                match serde_json::from_value(claim["driver_attempt"].clone()) {
                    Ok(driver) => driver,
                    Err(error) => return Some(fail(format!("invalid recovery driver: {error}"))),
                };
            let result = match fs::read(directory.join("result.json"))
                .map_err(|e| e.to_string())
                .and_then(|bytes| super::dispatch::parse_operation_result(&bytes))
            {
                Ok(result) => result,
                Err(error) => return Some(fail(error)),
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
            if let Err(error) = super::dispatch::verify_recovery_binding(
                &directory,
                &binding.request,
                &state.active_attempt,
            ) {
                return Some(fail(error));
            }
            let current_claim = match fs::read(directory.join("claim.json"))
                .map_err(|e| e.to_string())
                .and_then(|bytes| super::dispatch::parse_operation_claim(&bytes))
            {
                Ok(value) => value,
                Err(error) => return Some(fail(error)),
            };
            if current_claim != claim {
                return Some(fail("recovery claim changed during verification"));
            }
            match super::dispatch::classify_recovery_terminal(
                &directory,
                recovery_owner_alive(&current_claim["owner"]),
            ) {
                Ok(current) if current == fact => {}
                Ok(_) => return Some(fail("recovery terminal changed during verification")),
                Err(error) => return Some(fail(error)),
            }
            let mut recovered = transition_state;
            if let Err(error) = recovered.accept_operation_recovery(&transition_request, &facts) {
                return Some(fail(format!("recovery transition refused: {error}")));
            }
            if renamed_phase {
                recovered.phase = state.phase.clone();
                recovered.next_action = NextAction::ResumeTask {
                    task_id: recovered.task_id.clone(),
                    phase: state.phase.clone(),
                };
            }
            let request_bytes = match serde_json::to_vec(&binding.request) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return Some(fail(format!("recovery request snapshot failed: {error}")))
                }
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
                return Some(fail(error));
            }
            let successor_record = json!({
                "schema_version": 1, "record_kind": "successor_v1",
                "operation_key": binding.request.operation_key,
                "original_lineage_id": lineage,
                "predecessor_attempt_id": binding.request.predecessor_attempt_id,
                "successor_attempt_id": successor_attempt,
                "request_sha256": digest(&request_bytes),
                "investigation_sha256": digest(&evidence),
                "old_revision": state.revision, "new_revision": recovered.revision,
            });
            let bytes = match serde_json::to_vec_pretty(&successor_record) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return Some(fail(format!("recovery successor encoding failed: {error}")))
                }
            };
            if let Err(error) = fs::create_dir_all(successor.parent().unwrap()) {
                return Some(fail(format!(
                    "recovery successor directory failed: {error}"
                )));
            }
            use std::io::Write;
            let mut file = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&successor)
            {
                Ok(file) => file,
                Err(error) => {
                    return Some(fail(format!("recovery successor claim failed: {error}")))
                }
            };
            if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
                return Some(fail(format!("recovery successor claim failed: {error}")));
            }
            #[cfg(test)]
            if let Err(error) = super::dispatch::recovery_stage("successor claim saved") {
                return Some(fail(error));
            }
            if let Err(error) = atomic_write(
                &path,
                &serde_json::to_vec_pretty(&recovered).unwrap_or_default(),
            ) {
                return Some(fail(format!(
                    "recovery coordinator persistence failed: {error}"
                )));
            }
            #[cfg(test)]
            if let Err(error) = super::dispatch::recovery_stage("coordinator persisted") {
                return Some(fail(error));
            }
            println!("recovery successor created");
            let successor_record: serde_json::Value = match fs::read(&successor)
                .map_err(|e| e.to_string())
                .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
            {
                Ok(record) => record,
                Err(error) => return Some(fail(error)),
            };
            let identity = super::dispatch::RecoverySuccessor {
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
            let prompt =
                PathBuf::from(record["canonical_prompt_path"].as_str().unwrap_or_default());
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
            if let Err(error) = super::dispatch::run_task_regressions(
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
        ContinuationAction::ResumeHost => Some(
            match resume_host(root, args.host_resume.clone().unwrap(), repair, observation) {
                Ok(()) => ExitCode::Success,
                Err(error) => fail(error),
            },
        ),
        ContinuationAction::Resume => {
            if resume_phase_handler(&args.phase).is_none() {
                if let Some(observation) = observation.as_mut() {
                    observation.invariant("inv-allowed-edge", false);
                }
                return Some(fail(format!(
                    "unhandled guarded resume phase '{}'",
                    args.phase
                )));
            }
            if let Some(observation) = observation.as_mut() {
                observation.invariant("inv-single-custody", state.active_attempt.is_none());
            }
            if state.active_attempt.is_some() {
                return Some(fail("active attempt exists; refusing provider start"));
            }
            if state
                .checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.consumed_receipt_id.is_none())
            {
                if let Some(observation) = observation.as_mut() {
                    observation.invariant("inv-allowed-edge", false);
                }
                return Some(fail("unconsumed checkpoint exists; refusing resume"));
            }
            let journal = root.join("projection-journal.json");
            if journal.exists() && super::report_capture::recover_run_journal(&journal).is_err() {
                return Some(fail("pending projection journal recovery failed"));
            }
            let prompt = super::pipeline_execution::current_worktree_root()
                .ok()
                .map(|cwd| {
                    cwd.join(".dev/plans")
                        .join(format!("{}.prompt.md", state.plan_scope))
                });
            let prompt = match prompt.and_then(|p| fs::canonicalize(p).ok()) {
                Some(p) => p,
                None => return Some(fail("resume entry-latch prompt unavailable")),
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
            let preflight = super::pipeline_preflight::cmd_pipeline_preflight_observed(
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
                return Some(fail("resume entry latch did not pass"));
            }
            if let Ok(pin) = super::pipeline_preflight::read_pin(&prompt) {
                if pin.dispatch_mode == super::pipeline_preflight::DispatchMode::HostSubagent {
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
            if let Err(error) = atomic_write(
                &path,
                &serde_json::to_vec_pretty(&state).unwrap_or_default(),
            ) {
                return Some(fail(error.to_string()));
            }
            if matches!(args.phase.as_str(), "implement" | "fix") {
                let task = args.task.as_deref().unwrap_or_default();
                return Some(implement_segment(
                    &mut state,
                    &path,
                    root,
                    &prompt,
                    task,
                    args.phase == "fix",
                    repair,
                    args.route_binding.clone(),
                    custody.expect("writing entry holds operation custody"),
                    fix_successor,
                ));
            }
            if args.phase == "converge" {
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
                let convergence =
                    super::converge_check::cmd_pipeline_converge_check(&converge_args);
                if let Some(observation) = observation.as_mut() {
                    observation
                        .invariant("inv-completed-evidence", convergence == ExitCode::Success);
                }
                if convergence != ExitCode::Success {
                    let oversized = fs::read_to_string(&converge_receipt).is_ok_and(|receipt| {
                        receipt
                            .lines()
                            .any(|line| line.starts_with("| prompt-size | fail |"))
                    });
                    if oversized {
                        state.next_action = NextAction::Blocked {
                            reason: super::pipeline_handback_check::PROMPT_SIZE_REASON.into(),
                        };
                        state.revision = state.revision.saturating_add(1);
                        if let Err(error) = atomic_write(
                            &path,
                            &serde_json::to_vec_pretty(&state).unwrap_or_default(),
                        ) {
                            return Some(fail(error.to_string()));
                        }
                    }
                    println!("{}", state.bounded_status());
                    return Some(convergence);
                }
                if oversized_close {
                    return Some(fail("resume entry latch did not pass"));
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
                let boundary = super::boundary_check::cmd_boundary_check(&boundary_args);
                if boundary != ExitCode::Success {
                    println!("{}", state.bounded_status());
                    return Some(boundary);
                }
                let prompt_text = match fs::read_to_string(&prompt) {
                    Ok(text) => text,
                    Err(error) => {
                        return Some(fail(format!("converged prompt unavailable: {error}")));
                    }
                };
                let slug = match prompt
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".prompt.md"))
                {
                    Some(slug) => slug,
                    None => return Some(fail("converged prompt has invalid name")),
                };
                let repo = match super::pipeline_execution::current_worktree_root() {
                    Ok(repo) => repo,
                    Err(error) => {
                        return Some(fail(format!("repository path unavailable: {error}")));
                    }
                };
                let source = repo.join(".dev/plans").join(format!("{slug}.md"));
                let state_surface = repo.join(".dev/state.md");
                let source_bytes = match fs::read(&source) {
                    Ok(bytes) => bytes,
                    Err(error) => return Some(fail(format!("source plan unavailable: {error}"))),
                };
                let state_bytes = match fs::read(&state_surface) {
                    Ok(bytes) => bytes,
                    Err(error) => return Some(fail(format!("state surface unavailable: {error}"))),
                };
                let prompt_bytes = prompt_text.as_bytes().to_vec();
                let remaining_tasks =
                    super::finalize_check::task_checkbox_projection(&prompt_text).unchecked;
                let journal = root.join("projection-journal.json");
                let projections = [
                    pipeline::projection_journal::Projection {
                        path: prompt.clone(),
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
                let applied =
                    super::report_capture::guard_run_journal(&journal).and_then(|_held| {
                        pipeline::projection_journal::apply(&journal, projections)
                            .map_err(|error| error.to_string())
                    });
                if let Err(error) = applied {
                    return Some(fail(format!(
                        "verified progress projection failed: {error}"
                    )));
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
                        return Some(fail("goal-backward checkpoint failed"));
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
                if let Err(error) = atomic_write(
                    &path,
                    &serde_json::to_vec_pretty(&state).unwrap_or_default(),
                ) {
                    return Some(fail(format!(
                        "convergence evidence persistence failed: {error}"
                    )));
                }
                println!("{}", state.bounded_status());
                return Some(ExitCode::Success);
            }
            if matches!(args.phase.as_str(), "test" | "audit") {
                let task = args.task.as_deref().unwrap_or_default();
                let worktree = match super::pipeline_execution::current_worktree_root() {
                    Ok(worktree) => worktree,
                    Err(error) => return Some(fail(error.to_string())),
                };
                let text = fs::read_to_string(&prompt).unwrap_or_default();
                let bounded = match pipeline::task_spec::acceptance_mode(&text, task) {
                    Ok(mode) => mode.is_some(),
                    Err(error) => return Some(fail(error.to_string())),
                };
                let audit = super::converge_check::audit_requirement_for(&worktree, &text, task);
                if args.phase == "audit" {
                    if let Some(reason) = super::dispatch::audit_open_refusal(task, &audit) {
                        eprintln!("gal pipeline: AUDIT refused: {reason}");
                        return Some(ExitCode::Error);
                    }
                }
                if args.phase == "test" && !bounded {
                    match super::documentation_verification::request_checkpoint(
                        custody.expect("writing entry holds operation custody"),
                        &mut state,
                        &worktree,
                        &prompt,
                        &text,
                        task,
                    ) {
                        Ok(true) => {
                            if let Err(error) = atomic_write(
                                &path,
                                &serde_json::to_vec_pretty(&state).unwrap_or_default(),
                            ) {
                                return Some(fail(error.to_string()));
                            }
                            println!("{}", state.bounded_status());
                            return Some(ExitCode::Success);
                        }
                        Ok(false) => {}
                        Err(error) => return Some(fail(error)),
                    }
                } else if args.phase == "audit" && audit.required && !bounded {
                    if let Err(error) = super::documentation_verification::require_audit_evidence(
                        &worktree, &prompt, &text, task,
                    ) {
                        eprintln!(
                            "{}",
                            super::documentation_verification::documentation_audit_refusal_line(
                                &error
                            )
                        );
                        return Some(ExitCode::Error);
                    }
                }
                if retry_ceiling_blocks(&mut state) {
                    if let Err(error) = atomic_write(
                        &path,
                        &serde_json::to_vec_pretty(&state).unwrap_or_default(),
                    ) {
                        return Some(fail(format!("retry ceiling persistence failed: {error}")));
                    }
                    println!("{}", state.bounded_status());
                    return Some(fail(
                        "retry limit exhausted; refusing further provider starts",
                    ));
                }
                for phase in guarded_phase_list(&args.phase, audit.required) {
                    let route = (phase == args.phase)
                        .then(|| args.route_binding.clone())
                        .flatten();
                    let (result, verdict) = match guarded_phase_dispatch(
                        &mut state,
                        &path,
                        &prompt,
                        task,
                        phase,
                        repair,
                        route,
                        custody.expect("writing entry holds operation custody"),
                        recovered_regressions && phase == "test",
                    ) {
                        Ok(outcome) => outcome,
                        Err(error) => return Some(fail(error)),
                    };
                    if state.has_pending_host_checkpoint() {
                        return Some(result);
                    }
                    if let Err(error) = sync_retry_handoff(&state, &prompt, task, phase, verdict) {
                        return Some(fail(error));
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
                            if let Err(error) = atomic_write(
                                &path,
                                &serde_json::to_vec_pretty(&state).unwrap_or_default(),
                            ) {
                                return Some(fail(format!(
                                    "retry action persistence failed: {error}"
                                )));
                            }
                        }
                        println!("{}", state.bounded_status());
                        return Some(if result == ExitCode::Success {
                            ExitCode::Success
                        } else {
                            result
                        });
                    }
                }
                state.phase = "converge".into();
                if let Some(action) = next_action_after_pass(task, "audit", audit.required) {
                    state.next_action = action;
                }
                if let Err(error) = atomic_write(
                    &path,
                    &serde_json::to_vec_pretty(&state).unwrap_or_default(),
                ) {
                    return Some(fail(format!(
                        "convergence action persistence failed: {error}"
                    )));
                }
                println!("{}", state.bounded_status());
                return Some(ExitCode::Success);
            }
            Some(fail(format!(
                "unhandled guarded resume phase '{}'",
                args.phase
            )))
        }
        ContinuationAction::Entry => None,
    }
}

/// Validate a task-quality receipt against its prompt and convention, then
/// consume it. The receipt must bind to HEAD.
fn submit_task_quality(
    state: &mut CoordinatorState,
    root: &Path,
    receipt: CheckpointReceipt,
    head: &str,
) -> Result<(), String> {
    let prompt_path = root
        .parent()
        .and_then(|_| super::pipeline_execution::current_worktree_root().ok())
        .and_then(|cwd| {
            fs::canonicalize(
                cwd.join(".dev/plans")
                    .join(format!("{}.prompt.md", state.plan_scope)),
            )
            .ok()
        });
    let prompt_text = match prompt_path
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
    {
        Some(text) => text,
        None => return Err("task-quality receipt prompt unavailable".into()),
    };
    let convention = Path::new("plugins/gal-core/conventions/task-quality.md");
    if !convention.is_file()
        || pipeline::task_spec::extract_plan_task_goal(&prompt_text, &state.task_id).is_err()
    {
        return Err("task-quality receipt validation failed".into());
    }
    let spec =
        match pipeline::task_spec::assemble_plan_task_spec(&pipeline::task_spec::TaskSpecInput {
            task_scope: &state.task_id,
            phase: &state.phase,
            prompt_path: prompt_path.as_ref().unwrap().to_string_lossy().as_ref(),
            prompt_body: &prompt_text,
            generated: "",
            git_branch: "",
            git_head: "",
            convention_hints: Some("plugins/gal-core/conventions/task-quality.md"),
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        }) {
            Ok(spec) => spec,
            Err(error) => return Err(format!("task-quality task spec invalid: {error}")),
        };
    if receipt.commit.as_deref() != Some(head) || spec.markdown.is_empty() {
        return Err("checkpoint receipt task-quality or commit binding mismatch".into());
    }
    state
        .consume_checkpoint_receipt(receipt)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Consume a bound boundary-widening receipt, then recheck the task boundary
/// with the implement branch's arguments. A passing recheck moves the task to
/// `test`. A rejected receipt blocks with `boundary-violation`.
fn submit_boundary_widening(
    custody: &OperationCustody,
    state: &mut CoordinatorState,
    root: &Path,
    receipt: CheckpointReceipt,
    head: &str,
) -> Result<(), String> {
    let worktree = super::pipeline_execution::current_worktree_root()
        .map_err(|error| format!("repository path unavailable: {error}"))?;
    let bound = state
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.commit.as_deref())
        .is_some_and(|commit| commit == head || is_ancestor(&worktree, commit, head));
    if !bound {
        return Err("boundary-widening checkpoint commit binding mismatch".into());
    }
    let accepted = receipt.accepted;
    state
        .consume_checkpoint_receipt(receipt)
        .map_err(|error| error.to_string())?;
    if !accepted {
        state.next_action = NextAction::Blocked {
            reason: "boundary-violation".into(),
        };
        return Ok(());
    }
    let prompt = fs::canonicalize(
        worktree
            .join(".dev/plans")
            .join(format!("{}.prompt.md", state.plan_scope)),
    )
    .map_err(|error| format!("boundary-widening prompt unavailable: {error}"))?;
    let recheck_receipt = root.join(format!(
        "boundary-widening-recheck-{}.receipt.md",
        state.revision
    ));
    let boundary_args = vec![
        "boundary-check".into(),
        prompt.to_string_lossy().into_owned(),
        "--task".into(),
        state.task_id.clone(),
        "--receipt".into(),
        recheck_receipt.to_string_lossy().into_owned(),
    ];
    let boundary = super::boundary_check::cmd_boundary_check(&boundary_args);
    let boundary_text = fs::read_to_string(&recheck_receipt).unwrap_or_default();
    if boundary == ExitCode::Success && boundary_text.contains("pass") {
        let task = state.task_id.clone();
        queue_test_verification(custody, state, &worktree, &prompt, &task)?;
    } else {
        state.next_action = NextAction::Blocked {
            reason: "boundary-widening-recheck-failed".into(),
        };
    }
    Ok(())
}

/// Report whether `commit` is an ancestor of `head` in the worktree.
fn is_ancestor(worktree: &Path, commit: &str, head: &str) -> bool {
    std::process::Command::new("git")
        .current_dir(worktree)
        .args(["merge-base", "--is-ancestor", commit, head])
        .status()
        .is_ok_and(|status| status.success())
}

/// Apply the retry floor and report whether the retry ceiling blocks a provider
/// start. A blocked result sets `Blocked { reason: "retry-limit-exhausted" }`
/// but leaves persistence to the caller.
fn retry_ceiling_blocks(state: &mut CoordinatorState) -> bool {
    state.retry.max_attempts = state.retry.max_attempts.max(3);
    if state.retry.max_attempts > 0 && state.retry.attempt >= state.retry.max_attempts {
        state.next_action = NextAction::Blocked {
            reason: "retry-limit-exhausted".into(),
        };
        return true;
    }
    false
}

fn queue_test_verification(
    custody: &OperationCustody,
    state: &mut CoordinatorState,
    repo: &Path,
    prompt: &Path,
    task: &str,
) -> Result<(), String> {
    state.phase = "test".into();
    state.next_action = NextAction::StartTask {
        task_id: task.into(),
        phase: "test".into(),
    };
    let text = fs::read_to_string(prompt).map_err(|e| e.to_string())?;
    if pipeline::task_spec::acceptance_mode(&text, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        super::documentation_verification::request_checkpoint(
            custody, state, repo, prompt, &text, task,
        )?;
    }
    Ok(())
}

/// Run one implement segment for the guarded `implement` phase or, with
/// `fix_mode`, the guarded `fix` phase. Both share the claim, dispatch, and
/// boundary check. `fix_mode` first applies the retry ceiling, appends `--fix`
/// to the dispatch, and records a retry when the dispatch fails. That failure
/// skips the boundary check.
fn implement_segment(
    state: &mut CoordinatorState,
    path: &Path,
    root: &Path,
    prompt: &Path,
    task: &str,
    fix_mode: bool,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    fix_successor: Option<&super::dispatch::RecoverySuccessor>,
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
fn implement_attempt(
    state: &mut CoordinatorState,
    path: &Path,
    root: &Path,
    prompt: &Path,
    task: &str,
    fix_mode: bool,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    fix_successor: Option<&super::dispatch::RecoverySuccessor>,
    release: Option<super::dispatch::FixReplayRelease>,
    redispatch: &mut Option<super::dispatch::FixReplayRelease>,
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
        let mut driver = super::dispatch::RegressionDriver::new(attempt, state.revision);
        driver.fix_successor = fix_successor.cloned();
        driver.fix_release = release;
        Some(driver)
    } else {
        None
    };
    let repo = repository_of(path);
    let head_before = repo.and_then(|repo| super::dispatch::host_head(repo).ok());
    let dispatched = super::dispatch::cmd_pipeline_inner_with_binding(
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
        Some(super::dispatch::PhaseFailure::RouteUnresolvable(_))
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
                        driver: Option<super::dispatch::RegressionDriver>|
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
            Some(super::dispatch::PhaseFailure::RouteUnresolvable(reason)) => {
                stop_unresolvable_route(state, "fix", reason);
            }
            Some(super::dispatch::PhaseFailure::Executor) => {
                let head_holds = head_before.is_some()
                    && head_before == repo.and_then(|repo| super::dispatch::host_head(repo).ok());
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
    let boundary = super::boundary_check::cmd_boundary_check(&boundary_args);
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
        let worktree = match super::pipeline_execution::current_worktree_root() {
            Ok(worktree) => worktree,
            Err(error) => return fail(error.to_string()),
        };
        if let Err(error) = queue_test_verification(custody, state, &worktree, prompt, task) {
            return fail(error);
        }
    } else {
        let head = match super::pipeline_execution::current_worktree_root()
            .map_err(|error| format!("repository path unavailable: {error}"))
            .and_then(|worktree| super::dispatch::host_head(&worktree))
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

/// Publish custody only after the immutable host attempt and started log exist.
pub(crate) fn publish_host_checkpoint(
    _custody: &OperationCustody,
    manifest: &dispatch::host_attempt_state::HostAttemptState,
) -> Result<(), String> {
    let root = manifest
        .worktree
        .join(".dev/pipeline")
        .join(safe_scope(&manifest.prompt)?);
    let _lock =
        EntryLock::acquire(root.join(".coordinator-revision-lock")).map_err(|e| e.to_string())?;
    let path = root.join("coordinator.json");
    let mut state: CoordinatorState =
        serde_json::from_value(read_bounded(&path)?).map_err(|e| e.to_string())?;
    if manifest.prompt_sha256.as_deref() != Some(&state.prompt_sha256)
        || state
            .active_attempt
            .as_ref()
            .is_none_or(|a| a.attempt_id != manifest.attempt_id)
    {
        return Err("host checkpoint prompt or attempt mismatch".into());
    }
    let checkpoint_id = format!("host-{}", manifest.attempt_id);
    state
        .checkpoint_host_subagent(
            checkpoint_id.clone(),
            manifest.run_id.clone(),
            Some(super::dispatch::host_head(&manifest.worktree)?),
        )
        .map_err(|e| e.to_string())?;
    atomic_write(
        &path,
        &serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let checkpoint = state.checkpoint.as_ref().unwrap();
    let binding = ResumeHostSubagent {
        checkpoint_id,
        expected_revision: state.revision,
        run_id: manifest.run_id.clone(),
        task_id: manifest.task.clone(),
        phase: manifest.phase.clone(),
        attempt_id: manifest.attempt_id.clone(),
        session_ref: "<session_ref>".into(),
        prompt_sha256: checkpoint.prompt_sha256.clone(),
        execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
        commit: checkpoint.commit.clone(),
        route_binding: None,
    };
    println!(
        "CLOSE: gal pipeline '{}' --require-codex-stop-v1 '{}'",
        manifest.prompt.display(),
        json!({"kind":"resume_host_subagent","binding":binding})
    );
    Ok(())
}

fn publish_host_terminal(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // Publish the digest first so a crash immediately after the log rename is recoverable.
    atomic_write(
        &path.with_extension("terminal.sha256"),
        digest(bytes).as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    atomic_write(path, bytes).map_err(|e| e.to_string())
}

fn resume_host(
    root: &Path,
    binding: ResumeHostSubagent,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    observation: &mut Option<super::report_capture::PipelineObservation>,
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
    let worktree = super::pipeline_execution::current_worktree_root()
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
        || binding.commit.as_deref() != Some(&super::dispatch::host_head(&worktree)?)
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
                ..Default::default()
            },
        );
        if closed.is_ok() {
            super::dispatch::capture_attempt_usage(
                &manifest.worktree,
                Some(manifest.prompt.as_path()),
                &manifest.attempt_id,
                Some(manifest.log_path.as_path()),
                None,
            );
            super::dispatch::capture_host_child_usage(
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
        || field("terminal_state") != Some("completed")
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
        super::converge_check::audit_requirement_for(&manifest.worktree, &text, &judged_task)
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

/// The closed key set of one resend record.
const RESEND_RECORD_KEYS: [&str; 8] = [
    "attempt_id",
    "kind",
    "task",
    "phase",
    "attempt_log",
    "terminal_state",
    "payload_bytes",
    "fix_fingerprint",
];

/// Record kind of a format resend.
const FORMAT_RESEND_KIND: &str = "format-resend";

/// Archive directory of one resend kind:
/// `.dev/pipeline/<scope>/<task>/<kind>/<phase>/attempt-<n>`, where `<n>` is
/// `RetryState.attempt` plus one.
fn resend_archive_dir(
    coordinator: &Path,
    task: &str,
    kind: &str,
    phase: &str,
    retry_attempt: u32,
) -> PathBuf {
    coordinator
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(task)
        .join(kind)
        .join(phase)
        .join(format!("attempt-{}", retry_attempt.saturating_add(1)))
}

/// One durable record written before a resend or a redispatch.
struct ResendRecord<'a> {
    attempt_id: &'a str,
    kind: &'a str,
    task: &'a str,
    phase: &'a str,
    attempt_log: Option<String>,
    terminal_state: Option<String>,
    fix_fingerprint: Option<String>,
}

/// The record files of one archive directory, as `(seq, path)` pairs.
fn resend_record_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".record.json"))
        })
        .collect()
}

/// Count the records of one archive directory. Payload files never count. A
/// routed attempt counts once per `attempt_id`, so a normal-path record and an
/// Entry backfill of the same attempt are one. Each host record counts, because
/// every rejected host placement shares the open attempt.
fn resend_record_count(dir: &Path, routed: bool) -> usize {
    let files = resend_record_files(dir);
    if !routed {
        return files.len();
    }
    files
        .iter()
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter_map(|value| value["attempt_id"].as_str().map(str::to_owned))
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// Write `<seq>.record.json` with create-new semantics, where `<seq>` is the
/// number of existing records plus one, and keep the rejected payload as
/// `<seq>.payload` when it has bytes. An existing file name fails the write.
fn write_resend_record(
    dir: &Path,
    record: &ResendRecord<'_>,
    payload: Option<&[u8]>,
) -> Result<PathBuf, String> {
    use std::io::Write as _;
    fs::create_dir_all(dir).map_err(|e| format!("resend archive unavailable: {e}"))?;
    let seq = resend_record_files(dir).len() + 1;
    let payload_bytes = payload.map_or(0, <[u8]>::len);
    let value = json!({
        "attempt_id": record.attempt_id,
        "kind": record.kind,
        "task": record.task,
        "phase": record.phase,
        "attempt_log": record.attempt_log,
        "terminal_state": record.terminal_state,
        "payload_bytes": payload_bytes,
        "fix_fingerprint": record.fix_fingerprint,
    });
    debug_assert_eq!(
        value.as_object().map(serde_json::Map::len),
        Some(RESEND_RECORD_KEYS.len())
    );
    let create_new = |path: &Path, bytes: &[u8]| -> Result<(), String> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .and_then(|mut file| file.write_all(bytes))
            .map_err(|e| format!("resend record {} unavailable: {e}", path.display()))
    };
    if let Some(bytes) = payload.filter(|bytes| !bytes.is_empty()) {
        create_new(&dir.join(format!("{seq}.payload")), bytes)?;
    }
    let path = dir.join(format!("{seq}.record.json"));
    create_new(
        &path,
        &serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?,
    )?;
    Ok(path)
}

/// Record kind of an executor redispatch.
const EXECUTOR_REDISPATCH_KIND: &str = "executor-redispatch";

/// Terminal state of a backfill record when no terminal attempt log exists.
/// It is a record-only value and never redispatchable.
const OWNER_DEAD_TERMINAL_STATE: &str = "owner-dead";

/// The repository root above `.dev/pipeline/<scope>/coordinator.json`.
fn repository_of(coordinator: &Path) -> Option<&Path> {
    coordinator.ancestors().nth(4)
}

/// Record a fix executor failure. Within the budget, create the release marker
/// and return the in-process release of the redispatch. Past the budget, stop
/// as `executor-failure:fix`.
fn redispatch_fix(
    state: &mut CoordinatorState,
    path: &Path,
    task: &str,
    attempt_id: &str,
    fingerprint: Option<String>,
    head_holds: bool,
) -> Result<Option<super::dispatch::FixReplayRelease>, String> {
    let dir = resend_archive_dir(
        path,
        task,
        EXECUTOR_REDISPATCH_KIND,
        "fix",
        state.retry.attempt,
    );
    if !executor_redispatch_allowed(resend_record_count(&dir, true)) {
        state.next_action = NextAction::Blocked {
            reason: "executor-failure:fix".into(),
        };
        return Ok(None);
    }
    let (attempt_log, terminal_state) =
        latest_attempt_log(&path.parent().unwrap_or(Path::new(".")).join(task));
    let record = write_resend_record(
        &dir,
        &ResendRecord {
            attempt_id,
            kind: EXECUTOR_REDISPATCH_KIND,
            task,
            phase: "fix",
            attempt_log,
            terminal_state,
            fix_fingerprint: fingerprint.clone(),
        },
        None,
    )?;
    // A redispatch without its create-new marker is not released.
    let marker = record
        .to_string_lossy()
        .replace(".record.json", ".released");
    let marker_created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
        .is_ok();
    Ok(Some(super::dispatch::FixReplayRelease {
        fingerprint: fingerprint.unwrap_or_default(),
        task: task.to_owned(),
        phase: "fix".into(),
        last_attempt_holds: head_holds,
        marker_created,
    }))
}

/// Whether `triage` allows one more executor redispatch after `records`.
fn executor_redispatch_allowed(records: usize) -> bool {
    backfill_disposition(records)
        == pipeline::failure_triage::FailureDisposition::ExecutorRedispatchSameRole
}

/// The role that runs one phase, for the route stop detail.
fn phase_role(phase: &str) -> &'static str {
    match phase {
        "test" => "TESTER",
        "audit" => "AUDITOR",
        _ => "CODER",
    }
}

/// Persist the immediate stop of an unresolvable route on `state`.
fn stop_unresolvable_route(state: &mut CoordinatorState, phase: &str, reason: &str) {
    state.retry.last_failure = Some(format!("route-unresolvable:{}:{reason}", phase_role(phase)));
    state.next_action = NextAction::Blocked {
        reason: format!("executor-failure:{phase}"),
    };
}

/// Whether the record of `attempt_id` exists in the archive of either kind.
fn attempt_has_record(
    coordinator: &Path,
    task: &str,
    phase: &str,
    retry_attempt: u32,
    attempt_id: &str,
) -> bool {
    [FORMAT_RESEND_KIND, EXECUTOR_REDISPATCH_KIND]
        .into_iter()
        .any(|kind| {
            resend_record_files(&resend_archive_dir(
                coordinator,
                task,
                kind,
                phase,
                retry_attempt,
            ))
            .iter()
            .filter_map(|path| fs::read(path).ok())
            .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .any(|value| value["attempt_id"] == attempt_id)
        })
}

/// Whether Entry backfills an attempt. The owner must be gone, no record of
/// either kind may name the attempt, the attempt must be routed, and a
/// terminal log that ends `completed` keeps the attach path.
fn backfill_applies(
    ownership: AttemptOwnership,
    has_record: bool,
    host: bool,
    completed_log: bool,
) -> bool {
    ownership == AttemptOwnership::Dead && !has_record && !host && !completed_log
}

/// Whether a backfilled attempt may be redispatched. Only a proof that the
/// executor stopped allows it: a terminal attempt log, or on Windows the held
/// operation custody together with the kill-on-close Job Object.
fn backfill_redispatch_allowed(has_terminal_log: bool, holds_custody: bool, windows: bool) -> bool {
    has_terminal_log || (holds_custody && windows)
}

/// Terminal state of a backfill record.
fn backfill_terminal_state(log_terminal_state: Option<&str>) -> String {
    log_terminal_state
        .unwrap_or(OWNER_DEAD_TERMINAL_STATE)
        .to_owned()
}

/// Disposition of a backfill from the record count after the backfill.
fn backfill_disposition(records_after: usize) -> pipeline::failure_triage::FailureDisposition {
    use pipeline::failure_triage::{triage, FailureKind, FailureTriageInput};
    let mut input = FailureTriageInput::of_kind(FailureKind::ExecutorFailure);
    // The backfill record counts, so a second record exhausts the budget.
    input.executor_redispatch_count = u32::try_from(records_after).unwrap_or(u32::MAX);
    triage(&input)
}

/// How Entry ended a backfill.
#[derive(Debug, PartialEq, Eq)]
enum BackfillOutcome {
    /// The attempt was closed. The next Entry redispatches.
    Redispatch { record: PathBuf },
    /// The redispatch budget is exhausted and the stop is persisted.
    Stop,
}

/// Backfill one dead routed attempt: write an executor-redispatch record, then
/// close the attempt or stop by `triage`. Without a proof that the executor
/// stopped, only the record is written and the current refusal stays, with
/// `state` left open.
#[allow(clippy::too_many_arguments)]
fn backfill_dead_attempt(
    coordinator_path: &Path,
    state: &mut CoordinatorState,
    attempt: &pipeline::coordinator::ActiveAttempt,
    terminal: Option<(&Path, &str)>,
    holds_custody: bool,
    windows: bool,
) -> Result<BackfillOutcome, String> {
    let log_state = terminal.and_then(|(_, log)| {
        log.lines()
            .find_map(|line| line.strip_prefix("terminal_state:"))
            .map(str::trim)
    });
    let dir = resend_archive_dir(
        coordinator_path,
        &state.task_id,
        EXECUTOR_REDISPATCH_KIND,
        &attempt.phase,
        state.retry.attempt,
    );
    let record = write_resend_record(
        &dir,
        &ResendRecord {
            attempt_id: &attempt.attempt_id,
            kind: EXECUTOR_REDISPATCH_KIND,
            task: &state.task_id.clone(),
            phase: &attempt.phase,
            attempt_log: terminal.map(|(path, _)| path.to_string_lossy().replace('\\', "/")),
            terminal_state: Some(backfill_terminal_state(log_state)),
            fix_fingerprint: None,
        },
        None,
    )?;
    if !backfill_redispatch_allowed(terminal.is_some(), holds_custody, windows) {
        return Err("attempt-owner-unknown: no terminal attempt log proves completion".into());
    }
    let evidence = match terminal {
        Some((path, log)) => format!("attempt-log:{}:{}", path.display(), digest(log.as_bytes())),
        None => format!("{EXECUTOR_REDISPATCH_KIND}:{OWNER_DEAD_TERMINAL_STATE}"),
    };
    state
        .finish_attempt(&attempt.attempt_id, Some(evidence))
        .map_err(|_| "attempt terminal transition failed".to_owned())?;
    let outcome = match backfill_disposition(resend_record_count(&dir, true)) {
        pipeline::failure_triage::FailureDisposition::ExecutorRedispatchSameRole => {
            BackfillOutcome::Redispatch { record }
        }
        _ => {
            state.next_action = NextAction::Blocked {
                reason: format!("executor-failure:{}", attempt.phase),
            };
            BackfillOutcome::Stop
        }
    };
    atomic_write(
        coordinator_path,
        &serde_json::to_vec_pretty(&*state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("attempt backfill persistence failed: {e}"))?;
    Ok(outcome)
}

/// What `resume_host` does after a rejected host placement.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HostRejectionAction {
    /// Keep the current behavior.
    None,
    /// Write one format-resend record and keep the attempt open.
    WriteRecord,
    /// Persist `Blocked` with this reason in one coordinator write.
    Stop(String),
}

/// Decide the action after a rejected host placement from the captured kind,
/// the record count and the coordinator phase.
fn host_rejection_action(
    kind: &HostCloseFailure,
    record_count: usize,
    phase: &str,
) -> HostRejectionAction {
    use super::dispatch::PhaseFailure;
    use pipeline::failure_triage::{triage, FailureDisposition, FailureKind, FailureTriageInput};
    match kind {
        HostCloseFailure::Kind(PhaseFailure::Format) => {
            let mut input = FailureTriageInput::of_kind(FailureKind::Format);
            input.format_resend_count = u32::try_from(record_count).unwrap_or(u32::MAX);
            match triage(&input) {
                FailureDisposition::FormatResendSameRole => HostRejectionAction::WriteRecord,
                _ => HostRejectionAction::Stop(format!("format-repair:{phase}")),
            }
        }
        HostCloseFailure::Kind(PhaseFailure::Executor) => {
            if executor_redispatch_allowed(record_count) {
                HostRejectionAction::WriteRecord
            } else {
                HostRejectionAction::Stop(format!("executor-failure:{phase}"))
            }
        }
        HostCloseFailure::Kind(PhaseFailure::RepairRoundsExhausted) => {
            HostRejectionAction::Stop(format!("format-repair-exhausted:{phase}"))
        }
        _ => HostRejectionAction::None,
    }
}
/// Act on a rejected host placement before `resume_host` returns its error.
/// The first two format rejections write one record each and leave the
/// coordinator bytes unchanged, so the attempt and its checkpoint stay open.
/// The third persists the stop in one coordinator write.
fn host_rejection_follow_up(
    state: &mut CoordinatorState,
    path: &Path,
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    failure: &HostCloseFailure,
) -> Result<(), String> {
    let phase = state.phase.clone();
    let task = state.task_id.clone();
    let executor = matches!(
        failure,
        HostCloseFailure::Kind(super::dispatch::PhaseFailure::Executor)
    );
    let kind = if executor {
        EXECUTOR_REDISPATCH_KIND
    } else {
        FORMAT_RESEND_KIND
    };
    let dir = resend_archive_dir(path, &task, kind, &phase, state.retry.attempt);
    match host_rejection_action(failure, resend_record_count(&dir, false), &phase) {
        HostRejectionAction::None => Ok(()),
        HostRejectionAction::WriteRecord => {
            let attempt_id = state
                .active_attempt
                .as_ref()
                .map_or_else(|| manifest.attempt_id.clone(), |a| a.attempt_id.clone());
            let payload = manifest
                .receipt_path
                .as_ref()
                .and_then(|receipt| fs::read(receipt).ok());
            write_resend_record(
                &dir,
                &ResendRecord {
                    attempt_id: &attempt_id,
                    kind,
                    task: &task,
                    phase: &phase,
                    attempt_log: Some(manifest.log_path.to_string_lossy().replace('\\', "/")),
                    terminal_state: None,
                    fix_fingerprint: None,
                },
                payload.as_deref(),
            )
            .map(|_| ())
        }
        HostRejectionAction::Stop(reason) => {
            // Change only the next action of the persisted coordinator, so the
            // open attempt and its pending checkpoint stay as they are.
            let mut persisted: CoordinatorState =
                serde_json::from_value(read_bounded(path)?).map_err(|e| e.to_string())?;
            persisted.next_action = NextAction::Blocked { reason };
            atomic_write(
                path,
                &serde_json::to_vec_pretty(&persisted).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("format stop persistence failed: {e}"))?;
            state.next_action = persisted.next_action;
            Ok(())
        }
    }
}

/// Resend a host result that was placed and consumed but judged a format or an
/// executor failure: write one record, keep the placed block as the payload, remove it
/// from the prompt and re-enter the same phase. The orchestrator opens a new
/// host attempt. At the triage limit the phase stops as `format-repair`.
fn host_consumed_format_follow_up(
    state: &mut CoordinatorState,
    path: &Path,
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    task: &str,
    phase: &str,
    failure: pipeline::failure_triage::FailureKind,
) -> Result<(), String> {
    use pipeline::failure_triage::{triage, FailureDisposition, FailureKind, FailureTriageInput};
    let executor = failure == FailureKind::ExecutorFailure;
    let (kind, stop) = if executor {
        (EXECUTOR_REDISPATCH_KIND, "executor-failure")
    } else {
        (FORMAT_RESEND_KIND, "format-repair")
    };
    let dir = resend_archive_dir(path, task, kind, phase, state.retry.attempt);
    let records = resend_record_count(&dir, false);
    let allowed = if executor {
        executor_redispatch_allowed(records)
    } else {
        let mut input = FailureTriageInput::of_kind(FailureKind::Format);
        input.format_resend_count = u32::try_from(records).unwrap_or(u32::MAX);
        triage(&input) == FailureDisposition::FormatResendSameRole
    };
    if !allowed {
        state.next_action = NextAction::Blocked {
            reason: format!("{stop}:{phase}"),
        };
        return Ok(());
    }
    let text = fs::read_to_string(&manifest.prompt)
        .map_err(|e| format!("{phase} prompt unavailable: {e}"))?;
    let section = if phase == "test" {
        "Test Results"
    } else {
        "Review Results"
    };
    let placed = task_result(&text, section, task);
    write_resend_record(
        &dir,
        &ResendRecord {
            attempt_id: &manifest.attempt_id,
            kind,
            task,
            phase,
            attempt_log: Some(manifest.log_path.to_string_lossy().replace('\\', "/")),
            terminal_state: Some("completed".into()),
            fix_fingerprint: None,
        },
        placed.as_deref().map(str::as_bytes),
    )?;
    if let Some(kept) = super::dispatch::remove_phase_result_section(&text, phase, task) {
        atomic_write(&manifest.prompt, kept.as_bytes())
            .map_err(|e| format!("{phase} result removal failed: {e}"))?;
    }
    state.next_action = NextAction::ResumeTask {
        task_id: task.to_owned(),
        phase: phase.to_owned(),
    };
    Ok(())
}

/// Kind of a failed host close.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HostCloseFailure {
    Kind(super::dispatch::PhaseFailure),
    /// `WorkdirChanged` keeps the current boundary repair route.
    BoundaryRoute,
}

/// Map a host close error and the coordinator phase to a failure kind. The
/// host manifest names `implement` for both a plain implement and a fix, so
/// only the coordinator phase tells a fix apart.
fn host_close_failure(
    error: &dispatch::run::HostAttemptCloseError,
    coordinator_phase: &str,
) -> HostCloseFailure {
    use super::dispatch::PhaseFailure;
    use dispatch::run::{HostAttemptCloseError as Close, HostAttemptPlacementOutcome};
    match error {
        Close::Placement(failure)
            if failure.outcome != HostAttemptPlacementOutcome::MayHaveWritten =>
        {
            HostCloseFailure::Kind(PhaseFailure::Format)
        }
        Close::NoWriteback if coordinator_phase == "fix" => {
            HostCloseFailure::Kind(PhaseFailure::Executor)
        }
        Close::WorkdirChanged => HostCloseFailure::BoundaryRoute,
        Close::Placement(_)
        | Close::NoWriteback
        | Close::Manifest
        | Close::Identity
        | Close::Claim
        | Close::Mutex
        | Close::Lease
        | Close::Log
        | Close::Session
        | Close::ModelEvidenceMissing
        | Close::ModelTierMismatch
        | Close::Prompt
        | Close::Receipt
        | Close::Publish
        | Close::PlacedNotPublished
        | Close::Cleanup => HostCloseFailure::Kind(PhaseFailure::Unclassified),
    }
}

/// Kind of a failed host resume close. A rejected placement takes the kind of
/// the placement step that rejected it, which `guarded_host_placement` captured.
fn host_resume_failure(
    error: &dispatch::run::HostAttemptCloseError,
    coordinator_phase: &str,
    placement: Option<super::dispatch::PhaseFailure>,
) -> HostCloseFailure {
    match (host_close_failure(error, coordinator_phase), placement) {
        (HostCloseFailure::Kind(super::dispatch::PhaseFailure::Format), Some(step)) => {
            HostCloseFailure::Kind(step)
        }
        (failure, _) => failure,
    }
}

fn guarded_host_placement<'a>(
    manifest: &'a dispatch::host_attempt_state::HostAttemptState,
    snapshot: &'a [u8],
    repair: &'a mut Option<super::format_repair::RepairInvocation>,
    kind: &'a std::cell::Cell<Option<super::dispatch::PhaseFailure>>,
) -> impl FnMut(&[u8]) -> Result<(), dispatch::run::HostAttemptPlacementFailure> + 'a {
    use super::dispatch::{rejected_host_placement, PhaseFailure};
    move |bytes| {
        if !pipeline::task_spec::is_writeback_in_scope(&manifest.phase) {
            return Ok(());
        }
        let derived = match repair.as_mut() {
            Some(invocation) => match invocation.candidate(bytes) {
                Ok((derived, _)) => derived,
                Err(error) => {
                    kind.set(Some(match error {
                        super::format_repair::RepairCandidateError::RoundsExhausted => {
                            PhaseFailure::RepairRoundsExhausted
                        }
                        super::format_repair::RepairCandidateError::Format(_) => {
                            PhaseFailure::Format
                        }
                    }));
                    return Err(rejected_host_placement(error));
                }
            },
            None => bytes.to_vec(),
        };
        let derived = super::dispatch::validate_bounded_host_receipt(manifest, snapshot, &derived)
            .map_err(|error| {
                kind.set(Some(error.phase_failure()));
                rejected_host_placement(error)
            })?;
        observe_host_phase(manifest, bytes).map_err(|error| {
            kind.set(Some(error.kind.clone()));
            rejected_host_placement(error)
        })?;
        let rendered = super::dispatch::testback_render_writeback(
            &manifest.worktree,
            &manifest.prompt,
            snapshot,
            &derived,
            &manifest.phase,
            &manifest.task,
            manifest.receipt_format,
        )
        .map_err(|error| {
            // A receipt format that predates the tables is no payload problem, so no repair starts.
            let stale = error.starts_with(super::dispatch::AUDIT_FORMAT_STALE);
            kind.set(Some(if stale {
                PhaseFailure::Unclassified
            } else {
                PhaseFailure::Format
            }));
            rejected_host_placement(error)
        })?;
        atomic_write(&manifest.prompt, &rendered)
            .map_err(|error| super::dispatch::uncertain_host_placement(error.to_string()))
    }
}

fn recover_host_cleanup(
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    manifest_path: &Path,
) -> Result<(), String> {
    // Cleanup is idempotent after exact terminal validation. Never remove another owner's lease.
    let owner = format!("owner_token={}", manifest.attempt_id);
    let locks = manifest.worktree.join(dispatch::dispatch::LEASE_ROOT);
    let receipt = manifest
        .receipt_path
        .as_ref()
        .ok_or("host receipt path missing")?;
    for entry in fs::read_dir(&locks).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            continue;
        }
        let body = fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
        if body.lines().nth(1) != Some(&owner) {
            continue;
        }
        let recorded = body
            .lines()
            .next()
            .and_then(|v| v.strip_prefix("receipt="))
            .ok_or("host receipt lease malformed")?;
        if !path_matches(recorded, &receipt.to_string_lossy()) {
            return Err("host receipt lease path mismatch".into());
        }
        fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
    }
    match dispatch::dispatch::PromptWriterLease::reattach(
        &manifest.worktree,
        &manifest.prompt,
        &manifest.attempt_id,
    ) {
        Ok(mut lease) => lease.release_confirmed().map_err(|e| e.to_string())?,
        Err(dispatch::dispatch::DispatchError::LeaseMissing) => {}
        Err(error) => return Err(error.to_string()),
    }
    match fs::remove_dir(manifest_path.with_extension("close-claim")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    for path in [&manifest.snapshot_path, &manifest.spec_path] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let flags = windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
        | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH;
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            flags,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}
#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(source, target)
}

pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent"))?;
    fs::create_dir_all(parent)?;
    // A coordinator write holds the operation lock and refuses a retired run.
    let _held = super::report_capture::guard_state_write(path, bytes)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = path.with_extension(format!("tmp-{nonce}"));
    fs::write(&tmp, bytes)?;
    if let Err(error) = replace_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}
fn read_bounded(path: &Path) -> Result<Value, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    if metadata.len() > MAX_RECORD {
        return Err("record exceeds size limit".into());
    }
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}
fn safe_scope(prompt: &Path) -> Result<String, String> {
    let name = prompt
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid prompt filename")?;
    let scope = name
        .strip_suffix(".prompt.md")
        .ok_or("guarded mode requires an execution prompt")?;
    if scope.is_empty()
        || !scope
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid prompt scope".into());
    }
    Ok(scope.to_string())
}
fn fail(message: impl AsRef<str>) -> ExitCode {
    eprintln!("gal pipeline: {}", message.as_ref());
    ExitCode::Error
}

/// Reconcile an existing attempt before the entry path can consume a grant or
/// start any later work. Unknown ownership is deliberately read-only.
fn reconcile_attempt(
    root: &Path,
    coordinator_path: &Path,
    state: &mut CoordinatorState,
    holds_custody: bool,
) -> Option<ExitCode> {
    if state.has_pending_host_checkpoint() {
        println!("{}", state.bounded_status());
        return Some(ExitCode::Success);
    }
    let attempt = state.active_attempt.clone()?;
    let (verdict, observed_pid, observed_birth) = match attempt.process_id {
        Some(pid) => {
            let birth = dispatch::dispatch::process_birth_identity(pid);
            match birth {
                Some(identity) if Some(identity.clone()) == attempt.process_birth => {
                    (AttemptOwnership::Live, Some(pid), Some(identity))
                }
                Some(_) => (AttemptOwnership::Unknown, Some(pid), birth),
                None if process_is_running(pid) => (AttemptOwnership::Unknown, Some(pid), None),
                None => (AttemptOwnership::Dead, Some(pid), None),
            }
        }
        None => (AttemptOwnership::Unknown, None, None),
    };
    let mut candidate = state.clone();
    let ownership = match candidate.recover_owner(OwnerObservation {
        verdict,
        observed_pid,
        observed_birth,
    }) {
        Ok(value) => value,
        Err(error) => return Some(fail(format!("attempt recovery failed: {error}"))),
    };
    match ownership {
        AttemptOwnership::Unknown => Some(fail(
            "attempt-owner-unknown: refusing kill, reclaim, or redispatch",
        )),
        AttemptOwnership::Live => {
            if let Err(error) = atomic_write(
                coordinator_path,
                &serde_json::to_vec_pretty(&candidate).unwrap_or_default(),
            ) {
                return Some(fail(format!(
                    "attempt wait transition persistence failed: {error}"
                )));
            }
            *state = candidate;
            println!(
                "gal pipeline: attempt={} ownership=live action=wait",
                attempt.attempt_id
            );
            Some(ExitCode::Success)
        }
        AttemptOwnership::Dead => {
            let terminal = find_terminal_attempt_log(root, &attempt.attempt_id);
            let completed = terminal.as_ref().is_some_and(|(_, log)| {
                log.lines().any(|line| {
                    line.strip_prefix("terminal_state:")
                        .is_some_and(|value| value.trim() == "completed")
                })
            });
            let has_record = attempt_has_record(
                coordinator_path,
                &state.task_id,
                &attempt.phase,
                state.retry.attempt,
                &attempt.attempt_id,
            );
            let host = state.pinned_mode.as_deref() == Some("host-subagent");
            if backfill_applies(AttemptOwnership::Dead, has_record, host, completed) {
                let outcome = backfill_dead_attempt(
                    coordinator_path,
                    &mut candidate,
                    &attempt,
                    terminal
                        .as_ref()
                        .map(|(path, log)| (path.as_path(), log.as_str())),
                    holds_custody,
                    cfg!(target_os = "windows"),
                );
                return Some(match outcome {
                    Ok(BackfillOutcome::Redispatch { record }) => {
                        *state = candidate;
                        println!(
                            "gal pipeline: attempt={} ownership=dead action=backfilled record={}",
                            attempt.attempt_id,
                            record.display()
                        );
                        ExitCode::Success
                    }
                    Ok(BackfillOutcome::Stop) => {
                        *state = candidate;
                        fail(format!(
                            "executor-failure:{}: the redispatch budget is exhausted",
                            attempt.phase
                        ))
                    }
                    Err(error) => fail(error),
                });
            }
            let Some((log_path, log)) = terminal else {
                return Some(fail(
                    "attempt-owner-unknown: no terminal attempt log proves completion",
                ));
            };
            let verified = format!(
                "attempt-log:{}:{}",
                log_path.display(),
                digest(log.as_bytes())
            );
            if candidate
                .finish_attempt(&attempt.attempt_id, Some(verified))
                .is_err()
            {
                return Some(fail("attempt terminal transition failed"));
            }
            if let Err(error) = atomic_write(
                coordinator_path,
                &serde_json::to_vec_pretty(&candidate).unwrap_or_default(),
            ) {
                return Some(fail(format!(
                    "attempt terminal transition persistence failed: {error}"
                )));
            }
            *state = candidate;
            println!(
                "gal pipeline: attempt={} ownership=dead action=attached log={}",
                attempt.attempt_id,
                log_path.display()
            );
            Some(ExitCode::Success)
        }
        AttemptOwnership::NotApplicable => {
            Some(fail("attempt recovery observation is not applicable"))
        }
    }
}

fn find_terminal_attempt_log(root: &Path, attempt_id: &str) -> Option<(PathBuf, String)> {
    for entry in fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(log) = fs::read_to_string(&path) else {
            continue;
        };
        if log
            .lines()
            .any(|line| line.trim() == format!("attempt_id:       {attempt_id}"))
            && log
                .lines()
                .any(|line| line.starts_with("terminal_state:") && !line.ends_with("started"))
        {
            return Some((path, log));
        }
    }
    None
}

fn completed_bound_attempt(root: &Path, attempt_id: &str, task: &str, phases: &[&str]) -> bool {
    let Some((_, log)) = find_terminal_attempt_log(root, attempt_id) else {
        return false;
    };
    let field = |name: &str| {
        log.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}:")))
            .map(str::trim)
    };
    field("task_id") == Some(task)
        && field("phase").is_some_and(|phase| phases.contains(&phase))
        && field("terminal_state") == Some("completed")
}

fn task_result(prompt: &str, section: &str, task: &str) -> Option<String> {
    let lines: Vec<_> = prompt.lines().collect();
    let section_start = lines
        .iter()
        .position(|line| line.trim() == format!("## {section}"))?;
    let section_end = lines[section_start + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map(|offset| section_start + 1 + offset)
        .unwrap_or(lines.len());
    let task_heading = format!("### [{task}]");
    let task_start = (section_start + 1..section_end)
        .rfind(|index| lines[*index].trim().starts_with(&task_heading))?;
    let task_end = (task_start + 1..section_end)
        .find(|index| lines[*index].starts_with("### "))
        .unwrap_or(section_end);
    Some(lines[task_start..task_end].join("\n"))
}

/// Read the explicit safety verdict from the phase's appended evidence line.
/// Free-form prose is deliberately never interpreted as a safety decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PipelineSafety {
    security_failed: bool,
    requires_out_of_allowlist_fix: bool,
    high_or_critical_finding_open: bool,
}

/// Kind of a rejected `Pipeline Evidence` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvidenceRejection {
    /// The line count, JSON shape, key set or a field value is wrong.
    Format,
    /// `executor_terminal_state` names a redispatchable executor failure.
    Executor,
    /// `executor_terminal_state` is `workdir-escape` or `workdir-changed`.
    Unclassified,
}

/// Parse the phase's `Pipeline Evidence` line. The check order is the line
/// count, the JSON object and its key set, then `executor_terminal_state`,
/// then every other field.
fn structured_security_gate(
    result: &str,
    phase: &str,
    task: &str,
) -> Result<PipelineSafety, EvidenceRejection> {
    use EvidenceRejection::Format;
    let mut evidence = result
        .lines()
        .filter_map(|line| line.strip_prefix("Pipeline Evidence:"));
    let raw = evidence.next().ok_or(Format)?.trim();
    if evidence.next().is_some() {
        return Err(Format);
    }
    let value: serde_json::Value = serde_json::from_str(raw).map_err(|_| Format)?;
    let object = value.as_object().ok_or(Format)?;
    let keys = PIPELINE_EVIDENCE_KEYS;
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err(Format);
    }
    let text = |key: &str| {
        object
            .get(key)
            .and_then(|value| value.as_str())
            .ok_or(Format)
    };
    match text("executor_terminal_state")? {
        "completed" => {}
        state if super::dispatch::REDISPATCHABLE_TERMINAL_STATES.contains(&state) => {
            return Err(EvidenceRejection::Executor);
        }
        "workdir-escape" | "workdir-changed" => return Err(EvidenceRejection::Unclassified),
        _ => return Err(Format),
    }
    let version = object
        .get("schema_version")
        .and_then(|value| value.as_u64())
        .ok_or(Format)?;
    let producer = text("producer")?;
    let task_id = text("task_id")?;
    let gates = object.get("gates").ok_or(Format)?;
    let out_of_allowlist = object
        .get("requires_out_of_allowlist_fix")
        .and_then(|value| value.as_bool())
        .ok_or(Format)?;
    if !matches!((phase, version), (_, 1) | ("test", 2))
        || task_id.is_empty()
        || !task_id.eq_ignore_ascii_case(task)
        || text("attempt_id")?.is_empty()
        || !matches!(producer.to_ascii_uppercase().as_str(), "TESTER" | "AUDITOR")
        || !producer.eq_ignore_ascii_case(if phase == "audit" {
            "AUDITOR"
        } else {
            "TESTER"
        })
        || !valid_evidence_hash(text("prompt_sha256")?, 64)
        || !valid_evidence_hash(text("head_sha")?, 40)
        || !valid_pipeline_gates_version(gates, version)
    {
        return Err(Format);
    }
    let round = object
        .get("repair_round")
        .and_then(|value| value.as_u64())
        .ok_or(Format)?;
    let fix_attempt = object.get("implement_fix_attempt_id").ok_or(Format)?;
    if (round == 0 && !fix_attempt.is_null())
        || (round > 0 && fix_attempt.as_str().is_none_or(str::is_empty))
    {
        return Err(Format);
    }
    let security_failed = match text("security_gate")? {
        "fail" => true,
        "pass" => false,
        _ => return Err(Format),
    };
    Ok(PipelineSafety {
        security_failed,
        requires_out_of_allowlist_fix: out_of_allowlist,
        high_or_critical_finding_open: pipeline_has_open_high_or_critical(gates),
    })
}

fn valid_evidence_hash(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Why a phase evidence observation refused a receipt, with its failure kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PhaseEvidenceRejection {
    pub(super) kind: super::dispatch::PhaseFailure,
    message: String,
}

impl PhaseEvidenceRejection {
    fn new(kind: super::dispatch::PhaseFailure, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PhaseEvidenceRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// An evidence store or snapshot error is not a triage failure.
impl From<String> for PhaseEvidenceRejection {
    fn from(message: String) -> Self {
        Self::new(super::dispatch::PhaseFailure::Unclassified, message)
    }
}

impl From<&str> for PhaseEvidenceRejection {
    fn from(message: &str) -> Self {
        Self::new(super::dispatch::PhaseFailure::Unclassified, message)
    }
}

impl From<PhaseEvidenceRejection> for String {
    fn from(rejection: PhaseEvidenceRejection) -> Self {
        rejection.message
    }
}

pub(crate) struct PhaseEvidenceCapture {
    run_id: String,
    task: String,
    phase: String,
    attempt: String,
    prompt_sha256: String,
    head_sha: String,
    membership: Option<super::dispatch::FrozenCriterionMembership>,
    snapshots: std::collections::BTreeMap<String, pipeline::report::ArtifactSnapshot>,
    workdir_observation_store: Option<pipeline::report::EvidenceStore>,
}

struct WorkdirObservationSample<'a> {
    terminal_state: Option<&'a TerminalState>,
    worktree: Option<&'a WorktreeObservation>,
    recorded_at_unix_ms: u64,
}

const WORKDIR_OBSERVATION_VERSION: u32 = 1;

/// The union of the canonical Files sets of the tasks one criterion covers.
/// A task whose Files field cannot be parsed refuses the whole set.
fn criterion_artifact_paths<'a>(
    prompt: &str,
    tasks: impl Iterator<Item = &'a str>,
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut paths = std::collections::BTreeSet::new();
    for task in tasks {
        paths.extend(
            pipeline::task_spec::parse_plan_task_files(prompt, task)
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(paths)
}

impl PhaseEvidenceCapture {
    pub(crate) fn prepare(
        repo: &Path,
        prompt: &Path,
        task: &str,
        phase: &str,
        attempt: &str,
        expect_workdir_observation: bool,
    ) -> Result<Option<Self>, String> {
        if !matches!(phase, "test" | "audit") {
            return Ok(None);
        }
        let pin_path = repo.join(super::dispatch::resolve_receipt_path(
            Some(prompt),
            None,
            "preflight.receipt.md",
        )?);
        let run_id = match fs::read_to_string(pin_path) {
            Ok(pin) => pin
                .lines()
                .find_map(|line| line.strip_prefix("run_id: "))
                .filter(|id| !id.is_empty())
                .ok_or("phase run identity missing")?
                .to_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if super::usage::git_common_dir_in(repo).is_err() {
                    return Ok(None);
                }
                format!("standalone-{attempt}")
            }
            Err(e) => return Err(e.to_string()),
        };
        let text = fs::read_to_string(prompt).map_err(|e| e.to_string())?;
        let membership = super::dispatch::load_criterion_membership(repo, prompt, task)?;
        let mut snapshots = std::collections::BTreeMap::new();
        if let Some(membership) = &membership {
            for binding in &membership.bindings {
                let paths = criterion_artifact_paths(
                    &text,
                    membership
                        .mappings
                        .iter()
                        .filter(|row| row.criterion_id == binding.criterion_id)
                        .map(|row| row.task_id.as_str()),
                )?;
                if paths.is_empty()
                    || digest(&serde_json::to_vec(&paths).map_err(|e| e.to_string())?)
                        != binding.artifact_set_sha256
                {
                    return Err("criterion artifact set does not match frozen binding".into());
                }
                snapshots.insert(
                    binding.criterion_id.clone(),
                    pipeline::report::artifact_snapshot(repo, &paths).map_err(|e| e.to_string())?,
                );
            }
        }
        let common = super::usage::git_common_dir_in(repo).map_err(|e| e.to_string())?;
        let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let capture = Self {
            run_id,
            task: task.to_owned(),
            phase: phase.to_owned(),
            attempt: attempt.to_owned(),
            prompt_sha256: digest(text.as_bytes()),
            head_sha: super::dispatch::host_head(repo)?,
            membership,
            snapshots,
            workdir_observation_store: expect_workdir_observation.then(|| store.clone()),
        };
        let mut content = json!({"run_id":capture.run_id,"task":capture.task,"phase":capture.phase,"attempt":capture.attempt,
            "prompt_sha256":capture.prompt_sha256,"head_sha":capture.head_sha,
            "membership":capture.membership.as_ref().map(|membership|membership.value()),"snapshots":capture.snapshots});
        if expect_workdir_observation {
            content["expected_workdir_observation_version"] = json!(WORKDIR_OBSERVATION_VERSION);
            content["evidence_refs"] = json!([{
                "scope": capture.run_id,
                "event_id": capture.workdir_observation_event_id(),
            }]);
        }
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: format!("phase-binding-{attempt}"),
                operation_id: attempt.into(),
                run_id: capture.run_id.clone(),
                plan_generation: Some(capture.prompt_sha256.clone()),
                task_id: Some(task.into()),
                attempt_id: Some(attempt.into()),
                parent_attempt_id: None,
                phase: phase.into(),
                source_kind: "phase-binding".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 0,
                content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
                content,
            })
            .map_err(|e| e.to_string())?;
        Ok(Some(capture))
    }

    fn workdir_observation_event_id(&self) -> String {
        format!("workdir-observation-{}", self.attempt)
    }

    pub(super) fn observe_workdir(
        &self,
        outcome: &dispatch::run::DispatchOutcome,
    ) -> Result<(), String> {
        if let Some(store) = &self.workdir_observation_store {
            let sample = WorkdirObservationSample {
                terminal_state: outcome.terminal_state.as_ref(),
                worktree: outcome.evidence.worktree_observation(),
                recorded_at_unix_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
            };
            self.publish_workdir_observation(store, &sample)?;
        }
        Ok(())
    }

    fn publish_workdir_observation(
        &self,
        store: &pipeline::report::EvidenceStore,
        sample: &WorkdirObservationSample<'_>,
    ) -> Result<pipeline::usage::Publication, String> {
        let worktree = sample.worktree;
        let status = match worktree.map(|observation| &observation.status) {
            Some(WorktreeObservationStatus::ObservedChange) => "observed-change",
            Some(WorktreeObservationStatus::Unchanged) => "unchanged",
            Some(WorktreeObservationStatus::Unavailable) => "unavailable",
            None => "unsampled",
        };
        let content = json!({
            "native_terminal_state": sample.terminal_state.map(TerminalState::as_str),
            "status": status,
            "sampled_before": worktree.map(|observation| &observation.sampled_before),
            "sampled_after": worktree.map(|observation| &observation.sampled_after),
            "before_paths_sha256": worktree.and_then(|observation| observation.before_paths_sha256.as_deref()),
            "after_paths_sha256": worktree.and_then(|observation| observation.after_paths_sha256.as_deref()),
            "changed_paths": worktree.and_then(|observation| observation.changed_paths.as_deref()),
        });
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: self.workdir_observation_event_id(),
                operation_id: self.attempt.clone(),
                run_id: self.run_id.clone(),
                plan_generation: Some(self.prompt_sha256.clone()),
                task_id: Some(self.task.clone()),
                attempt_id: Some(self.attempt.clone()),
                parent_attempt_id: None,
                phase: self.phase.clone(),
                source_kind: "workdir-observation".into(),
                source_version: WORKDIR_OBSERVATION_VERSION.to_string(),
                recorded_at_unix_ms: sample.recorded_at_unix_ms,
                content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
                content,
            })
            .map_err(|e| e.to_string())
    }

    pub(super) fn observe(&self, repo: &Path, raw: &[u8]) -> Result<(), PhaseEvidenceRejection> {
        use pipeline::report::{ArtifactValidity, CriterionMapping, CriterionRow, CriterionStatus};
        let text = String::from_utf8_lossy(raw);
        let lines = text
            .lines()
            .filter_map(|line| line.strip_prefix("Pipeline Evidence:"))
            .collect::<Vec<_>>();
        let parsed = (lines.len() == 1)
            .then(|| serde_json::from_str::<Value>(lines[0]).ok())
            .flatten();
        let version = parsed
            .as_ref()
            .and_then(|value| value["schema_version"].as_u64());
        let validation = if version == Some(2) {
            self.validate_criteria(parsed.as_ref().unwrap(), &text)
        } else {
            Ok(())
        };
        let mut rows = Vec::new();
        let mut aggregates = serde_json::Map::new();
        if let Some(membership) = &self.membership {
            for binding in &membership.bindings {
                let expected = membership
                    .mappings
                    .iter()
                    .filter(|row| row.criterion_id == binding.criterion_id)
                    .map(|row| CriterionMapping {
                        tp_id: row.tp_id.clone(),
                        task_id: row.task_id.clone(),
                        gate_id: row.gate_id.clone(),
                    })
                    .collect::<std::collections::BTreeSet<_>>();
                let snapshot = &self.snapshots[&binding.criterion_id];
                let current = pipeline::report::artifact_snapshot(
                    repo,
                    &snapshot.entries.keys().cloned().collect(),
                );
                let mut validity = ArtifactValidity::new(snapshot.clone(), raw);
                let valid = match current {
                    Ok(current) => validity.check(&current, raw).map_err(str::to_owned)?,
                    Err(_) => {
                        validity.superseded = true;
                        CriterionStatus::Superseded
                    }
                };
                if snapshot.digest() != binding.artifact_snapshot_sha256 {
                    validity.superseded = true;
                }
                let mut criterion_rows = Vec::new();
                if validation.is_ok() && version == Some(2) {
                    if let Some(gates) = parsed.as_ref().and_then(|value| value["gates"].as_array())
                    {
                        for gate in gates {
                            for result in gate["criterion_results"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|result| {
                                    result["criterion_id"].as_str()
                                        == Some(binding.criterion_id.as_str())
                                })
                            {
                                let status = if valid == CriterionStatus::Superseded
                                    || validity.superseded
                                {
                                    CriterionStatus::Superseded
                                } else {
                                    criterion_outcome(result["outcome"].as_str())
                                };
                                let mapping = CriterionMapping {
                                    task_id: self.task.clone(),
                                    tp_id: result["tp_id"].as_str().unwrap().to_owned(),
                                    gate_id: gate["gate_id"].as_str().unwrap().to_owned(),
                                };
                                criterion_rows.push(CriterionRow {
                                    mapping: mapping.clone(),
                                    status,
                                });
                                rows.push(json!({"task_id": mapping.task_id, "tp_id": mapping.tp_id,
                                    "criterion_id": binding.criterion_id, "gate_id": mapping.gate_id,
                                    "source_kind": "test", "outcome": result["outcome"], "status": status,
                                    "binding_sha256": result["binding_sha256"], "evidence": result["evidence"],
                                    "artifact_validity": validity}));
                            }
                        }
                    }
                }
                aggregates.insert(
                    binding.criterion_id.clone(),
                    json!(pipeline::report::criterion_status(
                        &expected,
                        &criterion_rows
                    )),
                );
            }
        }
        let fields = phase_fields(parsed.as_ref());
        let missing = PIPELINE_EVIDENCE_KEYS
            .iter()
            .filter(|key| !fields.contains_key(**key))
            .copied()
            .collect::<Vec<_>>();
        let content = json!({"raw_content": text, "raw_bytes": raw, "pipeline_evidence": parsed,
            "fields": fields, "missing_fields": missing, "criterion_results": rows, "criterion_status": aggregates,
            "validation_error": validation.as_ref().err().map(ToString::to_string),
            "test_verdict": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Verdict")),
            "red_proof": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Red-proof base failure")),
            "independence": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Verification Independence")),
            "timing": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Timing"))});
        let common = super::usage::git_common_dir_in(repo).map_err(|e| e.to_string())?;
        let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let event_id = format!("phase-{}", self.attempt);
        match store.read(&self.run_id, &event_id) {
            Ok(previous) if previous.content["raw_bytes"] == content["raw_bytes"] => {
                return validation;
            }
            Ok(_) => return Err("phase evidence conflicts with retained attempt".into()),
            Err(pipeline::usage::StoreError::NotFound(_)) => {}
            Err(e) => return Err(e.to_string().into()),
        }
        let record = pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id,
            operation_id: self.attempt.clone(),
            run_id: self.run_id.clone(),
            plan_generation: Some(self.prompt_sha256.clone()),
            task_id: Some(self.task.clone()),
            attempt_id: Some(self.attempt.clone()),
            parent_attempt_id: None,
            phase: self.phase.clone(),
            source_kind: "phase".into(),
            source_version: version
                .map(|v| v.to_string())
                .unwrap_or_else(|| "missing".into()),
            recorded_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
            content,
        };
        store.publish(&record).map_err(|e| e.to_string())?;
        validation
    }

    fn validate_criteria(&self, value: &Value, raw: &str) -> Result<(), PhaseEvidenceRejection> {
        if self.phase != "test" || structured_security_gate(raw, "test", &self.task).is_err() {
            return Err(PhaseEvidenceRejection::new(
                super::dispatch::PhaseFailure::Format,
                "invalid TEST version 2 Pipeline Evidence",
            ));
        }
        if value["attempt_id"].as_str() != Some(&self.attempt)
            || value["prompt_sha256"].as_str() != Some(&self.prompt_sha256)
            || value["head_sha"].as_str() != Some(&self.head_sha)
        {
            return Err(PhaseEvidenceRejection::new(
                super::dispatch::PhaseFailure::Executor,
                "criterion receipt dispatch binding mismatch",
            ));
        }
        let membership = self
            .membership
            .as_ref()
            .filter(|m| !m.bindings.is_empty())
            .ok_or_else(|| {
                PhaseEvidenceRejection::new(
                    super::dispatch::PhaseFailure::Unclassified,
                    "TEST version 2 has no frozen criterion binding",
                )
            })?;
        self.validate_criterion_rows(value, membership)
            .map_err(|message| {
                PhaseEvidenceRejection::new(super::dispatch::PhaseFailure::Format, message)
            })
    }

    /// Check each criterion result row of a TEST version 2 receipt.
    fn validate_criterion_rows(
        &self,
        value: &Value,
        membership: &super::dispatch::FrozenCriterionMembership,
    ) -> Result<(), String> {
        let expected = membership
            .mappings
            .iter()
            .filter(|row| {
                row.task_id == self.task
                    && matches!(
                        row.source_kind,
                        None | Some(pipeline::report::CriterionSource::Test)
                    )
            })
            .map(|row| {
                (
                    (row.tp_id.as_str(), row.criterion_id.as_str()),
                    row.gate_id.as_str(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut seen = std::collections::BTreeSet::new();
        for gate in value["gates"].as_array().ok_or("gates missing")? {
            for row in gate["criterion_results"]
                .as_array()
                .ok_or("criterion_results missing")?
            {
                let object = row.as_object().ok_or("criterion result is not an object")?;
                if object.len() != PIPELINE_CRITERION_RESULT_KEYS.len()
                    || PIPELINE_CRITERION_RESULT_KEYS
                        .iter()
                        .any(|key| !object.contains_key(*key))
                {
                    return Err("criterion result keys mismatch".into());
                }
                let tp = row["tp_id"].as_str().ok_or("tp_id missing")?;
                let criterion = row["criterion_id"].as_str().ok_or("criterion_id missing")?;
                if expected.get(&(tp, criterion)).copied() != gate["gate_id"].as_str()
                    || !seen.insert((tp, criterion))
                {
                    return Err("unknown or duplicate criterion combination".into());
                }
                let binding = membership
                    .bindings
                    .iter()
                    .find(|binding| binding.criterion_id == criterion)
                    .ok_or("criterion binding missing")?;
                let binding_digest = digest(
                    &serde_json::to_vec(&serde_json::to_value(binding).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?,
                );
                if row["binding_sha256"].as_str() != Some(&binding_digest) {
                    return Err("criterion binding digest mismatch".into());
                }
                if !matches!(
                    row["outcome"].as_str(),
                    Some("pass" | "fail" | "not-run" | "unverified")
                ) || row["evidence"].as_array().is_none_or(|items| {
                    items.is_empty()
                        || items
                            .iter()
                            .any(|item| item.as_str().is_none_or(|text| text.trim().is_empty()))
                }) {
                    return Err("invalid criterion outcome or evidence".into());
                }
            }
        }
        if seen.len() != expected.len() {
            return Err("missing criterion combination".into());
        }
        Ok(())
    }
}

fn phase_fields(value: Option<&Value>) -> serde_json::Map<String, Value> {
    PIPELINE_EVIDENCE_KEYS
        .iter()
        .filter_map(|key| {
            let value = value?.get(*key)?;
            let valid = match *key {
                "schema_version" | "repair_round" => value.as_u64().is_some(),
                "requires_out_of_allowlist_fix" => value.is_boolean(),
                "implement_fix_attempt_id" => {
                    value.is_null() || value.as_str().is_some_and(|text| !text.is_empty())
                }
                "gates" => value.is_array(),
                "prompt_sha256" => value
                    .as_str()
                    .is_some_and(|text| valid_evidence_hash(text, 64)),
                "head_sha" => value
                    .as_str()
                    .is_some_and(|text| valid_evidence_hash(text, 40)),
                "security_gate" => matches!(value.as_str(), Some("pass" | "fail")),
                _ => value.as_str().is_some_and(|text| !text.trim().is_empty()),
            };
            valid.then(|| ((*key).into(), value.clone()))
        })
        .collect()
}

fn criterion_outcome(outcome: Option<&str>) -> pipeline::report::CriterionStatus {
    use pipeline::report::CriterionStatus;
    match outcome {
        Some("pass" | "accepted") => CriterionStatus::Pass,
        Some("fail") => CriterionStatus::Fail,
        _ => CriterionStatus::Unverified,
    }
}

pub(super) fn observe_host_phase(
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    raw: &[u8],
) -> Result<(), PhaseEvidenceRejection> {
    if !matches!(manifest.phase.as_str(), "test" | "audit") {
        return Ok(());
    }
    let common = match super::usage::git_common_dir_in(&manifest.worktree) {
        Ok(common) => common,
        Err(_) => return Ok(()),
    };
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    let record = match store.read(
        &manifest.run_id,
        &format!("phase-binding-{}", manifest.attempt_id),
    ) {
        Ok(record) => record,
        Err(pipeline::usage::StoreError::NotFound(_)) => return Ok(()),
        Err(e) => return Err(e.to_string().into()),
    };
    let content = record.content;
    let text = |key: &str| {
        content[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("phase binding {key} missing"))
    };
    let capture = PhaseEvidenceCapture {
        run_id: text("run_id")?,
        task: text("task")?,
        phase: text("phase")?,
        attempt: text("attempt")?,
        prompt_sha256: text("prompt_sha256")?,
        head_sha: text("head_sha")?,
        membership: if content["membership"].is_null() {
            None
        } else {
            Some(super::dispatch::FrozenCriterionMembership::parse(
                &content["membership"],
            )?)
        },
        snapshots: serde_json::from_value(content["snapshots"].clone())
            .map_err(|e| e.to_string())?,
        workdir_observation_store: None,
    };
    capture.observe(&manifest.worktree, raw)
}

pub(crate) fn criterion_observations(repo: &Path, prompt: &Path, task: Option<&str>) -> String {
    let read = || -> Result<Value, String> {
        use pipeline::report::{ArtifactValidity, CriterionMapping, CriterionRow, CriterionStatus};
        let pin_path = repo.join(super::dispatch::resolve_receipt_path(
            Some(prompt),
            None,
            "preflight.receipt.md",
        )?);
        let pin = match fs::read_to_string(pin_path) {
            Ok(pin) => pin,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
            Err(e) => return Err(e.to_string()),
        };
        let run = pin
            .lines()
            .find_map(|line| line.strip_prefix("run_id: "))
            .ok_or("criterion run missing")?;
        let common = super::usage::git_common_dir_in(repo).map_err(|e| e.to_string())?;
        let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let mut records = Vec::new();
        let mut cursor = None;
        loop {
            let page = store
                .list_page(run, cursor.as_deref(), 256)
                .map_err(|e| e.to_string())?;
            for entry in page.entries {
                records.push(
                    store
                        .read(run, &entry.record_id)
                        .map_err(|e| e.to_string())?,
                );
            }
            cursor = page.next_after;
            if cursor.is_none() {
                break;
            }
        }
        let mut memberships = std::collections::BTreeMap::new();
        let mut bindings = std::collections::BTreeMap::new();
        for record in records
            .iter()
            .filter(|record| record.source_kind == "criterion-membership")
        {
            let membership = super::dispatch::FrozenCriterionMembership::parse(&record.content)?;
            for binding in &membership.bindings {
                let key = (
                    binding.criterion_id.clone(),
                    digest(
                        &serde_json::to_vec(
                            &serde_json::to_value(binding).map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?,
                    ),
                );
                let expected = membership
                    .mappings
                    .iter()
                    .filter(|row| {
                        row.criterion_id == binding.criterion_id
                            && task.is_none_or(|task| row.task_id == task)
                    })
                    .map(|row| CriterionMapping {
                        task_id: row.task_id.clone(),
                        tp_id: row.tp_id.clone(),
                        gate_id: row.gate_id.clone(),
                    })
                    .collect::<std::collections::BTreeSet<_>>();
                bindings.insert(key.clone(), binding.clone());
                memberships
                    .entry(key)
                    .or_insert_with(std::collections::BTreeSet::new)
                    .extend(expected);
            }
        }
        if memberships.is_empty() {
            return Ok(Value::Null);
        }
        let orders = records
            .iter()
            .map(|record| {
                let sequence = super::report_capture::criterion_operation_sequence(&common, record);
                let order = sequence.and_then(|sequence| {
                    let ordinal = if record.source_kind == "phase" || record.source_kind == "test" {
                        Some(0)
                    } else {
                        record.content["result_sequence"].as_u64()
                    }?;
                    Some((sequence, ordinal))
                });
                (record.event_id.clone(), order)
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        records.sort_by_key(|record| orders[&record.event_id]);
        let mut results = std::collections::BTreeMap::new();
        let mut result_orders = std::collections::BTreeMap::new();
        let mut ambiguous_orders = std::collections::BTreeSet::new();
        let mut observations = Vec::new();
        for record in &records {
            let phase = record.source_kind == "phase"
                && record.content["pipeline_evidence"]["schema_version"] == 2;
            if !phase
                && !matches!(
                    record.source_kind.as_str(),
                    "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
                )
            {
                continue;
            }
            for row in record.content["criterion_results"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let Some(source) = row["source_kind"].as_str().or(if phase {
                    Some("test")
                } else {
                    Some(record.source_kind.as_str())
                }) else {
                    continue;
                };
                if !matches!(
                    source,
                    "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
                ) {
                    continue;
                }
                let (Some(criterion), Some(binding), Some(task_id), Some(tp), Some(gate)) = (
                    row["criterion_id"].as_str(),
                    row["binding_sha256"].as_str(),
                    row["task_id"].as_str(),
                    row["tp_id"].as_str(),
                    row["gate_id"].as_str(),
                ) else {
                    continue;
                };
                if task.is_some_and(|task| task != task_id) {
                    continue;
                }
                let key = (criterion.to_owned(), binding.to_owned());
                let mapping = CriterionMapping {
                    task_id: task_id.into(),
                    tp_id: tp.into(),
                    gate_id: gate.into(),
                };
                if !memberships
                    .get(&key)
                    .is_some_and(|expected| expected.contains(&mapping))
                {
                    continue;
                }
                let mut status = match row["outcome"].as_str() {
                    Some("accepted") if source != "owner-acceptance" => CriterionStatus::Unverified,
                    outcome => criterion_outcome(outcome),
                };
                let marker = format!(
                    "superseded-{}",
                    digest(format!("{}:{criterion}:{binding}", record.event_id).as_bytes())
                );
                let sticky = records.iter().any(|record| {
                    record.event_id == marker && record.source_kind == "criterion-validity"
                });
                let mut validity =
                    serde_json::from_value::<ArtifactValidity>(row["artifact_validity"].clone())
                        .ok();
                let artifact_status = if let Some(validity) = validity.as_mut() {
                    let paths = validity.snapshot.entries.keys().cloned().collect();
                    let binding = &bindings[&key];
                    if validity.snapshot.digest() != binding.artifact_snapshot_sha256
                        || digest(&serde_json::to_vec(&paths).map_err(|e| e.to_string())?)
                            != binding.artifact_set_sha256
                    {
                        status = CriterionStatus::Unverified;
                    }
                    let raw =
                        serde_json::from_value::<Vec<u8>>(record.content["raw_bytes"].clone())
                            .map_err(|e| e.to_string())?;
                    match pipeline::report::artifact_snapshot(repo, &paths) {
                        Ok(current) => validity.check(&current, &raw).map_err(str::to_owned)?,
                        Err(_) => CriterionStatus::Superseded,
                    }
                } else {
                    CriterionStatus::Unverified
                };
                let target_status = super::report_capture::criterion_result_validity(
                    &common, repo, prompt, record, row,
                );
                if sticky
                    || artifact_status == CriterionStatus::Superseded
                    || target_status == CriterionStatus::Superseded
                {
                    status = CriterionStatus::Superseded;
                    if !sticky {
                        let content = json!({"source_event_id":record.event_id,"criterion_id":criterion,"binding_sha256":binding,"status":"superseded"});
                        store
                            .publish(&pipeline::report::EvidenceRecord {
                                schema_version: 1,
                                event_id: marker,
                                operation_id: record.operation_id.clone(),
                                run_id: run.into(),
                                plan_generation: record.plan_generation.clone(),
                                task_id: record.task_id.clone(),
                                attempt_id: record.attempt_id.clone(),
                                parent_attempt_id: None,
                                phase: "criterion-observation".into(),
                                source_kind: "criterion-validity".into(),
                                source_version: "1".into(),
                                recorded_at_unix_ms: 0,
                                content_hash: digest(
                                    &serde_json::to_vec(&content).map_err(|e| e.to_string())?,
                                ),
                                content,
                            })
                            .map_err(|e| e.to_string())?;
                    }
                } else if artifact_status != CriterionStatus::Pass
                    || target_status != CriterionStatus::Pass
                    || row["evidence"].as_array().is_none_or(|items| {
                        items.is_empty()
                            || items
                                .iter()
                                .any(|item| item.as_str().is_none_or(|text| text.trim().is_empty()))
                    })
                {
                    status = CriterionStatus::Unverified;
                }
                let order = orders[&record.event_id];
                let order_key = (key.clone(), mapping.clone());
                if let Some(previous) = result_orders.insert(order_key.clone(), order) {
                    if order.is_none() || previous.is_none() {
                        ambiguous_orders.insert(order_key.clone());
                    }
                    if order.is_none() || previous.is_none() || order == previous {
                        status = CriterionStatus::Unverified;
                    }
                }
                if ambiguous_orders.contains(&order_key) {
                    status = CriterionStatus::Unverified;
                }
                observations.push(json!({"event_id":record.event_id,"task_id":task_id,"tp_id":tp,"criterion_id":criterion,"source_kind":source,"status":status}));
                results
                    .entry(key)
                    .or_insert_with(std::collections::BTreeMap::new)
                    .insert(mapping, status);
            }
        }
        let aggregates = memberships
            .into_iter()
            .map(|((criterion, binding), expected)| {
                let rows = results
                    .get(&(criterion.clone(), binding.clone()))
                    .into_iter()
                    .flat_map(|rows| rows.iter())
                    .map(|(mapping, status)| CriterionRow {
                        mapping: mapping.clone(),
                        status: *status,
                    })
                    .collect::<Vec<_>>();
                let status = pipeline::report::criterion_status(&expected, &rows);
                json!({"criterion_id":criterion,"binding_sha256":binding,"status":status})
            })
            .collect::<Vec<_>>();
        Ok(json!({"criteria":aggregates,"observations":observations}))
    };
    match read() {
        Ok(Value::Null) => String::new(),
        Ok(value) => format!("\nCriterion Evidence: {value}\n"),
        Err(error) => format!(
            "\nCriterion Evidence: {}\n",
            json!({"status":"unverified","reason":error})
        ),
    }
}

fn valid_pipeline_gates_version(value: &serde_json::Value, version: u64) -> bool {
    let Some(gates) = value.as_array() else {
        return false;
    };
    if gates.is_empty() {
        return false;
    }
    let mut gate_ids = std::collections::BTreeSet::new();
    let mut finding_ids = std::collections::BTreeSet::new();
    for gate in gates {
        let Some(gate) = gate.as_object() else {
            return false;
        };
        let keys = PIPELINE_GATE_KEYS;
        if gate.len() != keys.len() + usize::from(version == 2)
            || keys.iter().any(|key| !gate.contains_key(*key))
            || (version == 2
                && gate
                    .get("criterion_results")
                    .and_then(Value::as_array)
                    .is_none())
            || gate
                .get("gate_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
            || gate
                .get("premise_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
            || gate
                .get("premise_text")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
            || !matches!(
                gate.get("outcome").and_then(serde_json::Value::as_str),
                Some("pass" | "fail")
            )
            || !gate_ids.insert(
                gate.get("gate_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap()
                    .to_string(),
            )
        {
            return false;
        }
        let Some(findings) = gate.get("findings").and_then(serde_json::Value::as_array) else {
            return false;
        };
        for finding in findings {
            let Some(finding) = finding.as_object() else {
                return false;
            };
            let keys = PIPELINE_FINDING_KEYS;
            if finding.len() != keys.len()
                || keys.iter().any(|key| !finding.contains_key(*key))
                || finding
                    .get("finding_id")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(str::is_empty)
                || !matches!(
                    finding.get("severity").and_then(serde_json::Value::as_str),
                    Some("critical" | "high" | "medium" | "low")
                )
                || !matches!(
                    finding.get("origin").and_then(serde_json::Value::as_str),
                    Some("initial" | "fix-regression" | "missing-contract" | "pre-existing")
                )
                || !matches!(
                    finding
                        .get("resolution")
                        .and_then(serde_json::Value::as_str),
                    Some("open" | "fixed" | "dismissed")
                )
                || !finding_ids.insert(
                    finding
                        .get("finding_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap()
                        .to_string(),
                )
                || finding
                    .get("evidence")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(|items| {
                        items.is_empty()
                            || items
                                .iter()
                                .any(|item| item.as_str().is_none_or(str::is_empty))
                    })
            {
                return false;
            }
        }
    }
    true
}

fn pipeline_has_open_high_or_critical(value: &serde_json::Value) -> bool {
    value.as_array().is_some_and(|gates| {
        gates.iter().any(|gate| {
            gate.get("findings")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|findings| {
                    findings.iter().any(|finding| {
                        matches!(
                            finding.get("severity").and_then(serde_json::Value::as_str),
                            Some("high" | "critical")
                        ) && finding
                            .get("resolution")
                            .and_then(serde_json::Value::as_str)
                            == Some("open")
                    })
                })
        })
    })
}

fn repeated_repair_failure(prompt: &str, task: &str, root: &Path) -> Option<String> {
    let mut rounds: std::collections::BTreeMap<u64, (String, Vec<serde_json::Value>)> =
        std::collections::BTreeMap::new();
    let mut attempts = std::collections::BTreeSet::new();
    let mut fix_attempts = std::collections::BTreeSet::new();
    for line in prompt.lines() {
        let Some(raw) = line.strip_prefix("Pipeline Evidence:") else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
        let producer = value.get("producer")?.as_str()?;
        if !producer.eq_ignore_ascii_case("AUDITOR") {
            continue;
        }
        if structured_security_gate(line, "audit", task).is_err() {
            return None;
        }
        let round = value.get("repair_round")?.as_u64()?;
        if round == 0 {
            continue;
        }
        let fix_id = value.get("implement_fix_attempt_id")?.as_str()?.to_string();
        let attempt_id = value.get("attempt_id")?.as_str()?.to_string();
        if !completed_bound_attempt(root, &attempt_id, task, &["audit"])
            || !completed_bound_attempt(root, &fix_id, task, &["fix", "implement"])
            || !fix_attempts.insert(fix_id.clone())
        {
            return None;
        }
        if !attempts.insert(attempt_id) {
            return None;
        }
        let row = rounds
            .entry(round)
            .or_insert_with(|| (fix_id.clone(), Vec::new()));
        if row.0 != fix_id {
            return None;
        }
        row.1.push(value);
    }
    let mut latest_resolution: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut by_gate: std::collections::BTreeMap<
        (String, String, String),
        Vec<(u64, bool, Vec<String>)>,
    > = std::collections::BTreeMap::new();
    for (round, (_, records)) in &rounds {
        let mut gate_rows: std::collections::BTreeMap<
            (String, String, String),
            (bool, std::collections::BTreeSet<String>),
        > = std::collections::BTreeMap::new();
        for record in records {
            for gate in record.get("gates")?.as_array()? {
                let key = (
                    gate.get("gate_id")?.as_str()?.to_string(),
                    gate.get("premise_id")?.as_str()?.to_string(),
                    gate.get("premise_text")?.as_str()?.to_string(),
                );
                let failed = gate.get("outcome")?.as_str()? == "fail";
                let row = gate_rows
                    .entry(key)
                    .or_insert_with(|| (false, Default::default()));
                row.0 |= failed;
                for finding in gate.get("findings")?.as_array()? {
                    let id = finding.get("finding_id")?.as_str()?.to_string();
                    let resolution = finding.get("resolution")?.as_str()?.to_string();
                    latest_resolution.insert(id.clone(), resolution.clone());
                    if failed
                        && matches!(
                            finding.get("origin")?.as_str()?,
                            "fix-regression" | "missing-contract"
                        )
                        && resolution == "open"
                    {
                        row.1.insert(id);
                    }
                }
            }
        }
        for (key, (failed, finding_ids)) in gate_rows {
            by_gate.entry(key).or_default().push((
                *round,
                failed,
                finding_ids.into_iter().collect(),
            ));
        }
    }
    for ((gate, premise, _premise_text), observations) in by_gate {
        let mut previous_failure = None;
        for (round, failed, finding_ids) in observations {
            let failure = failed
                && finding_ids.iter().any(|id| {
                    latest_resolution
                        .get(id)
                        .is_some_and(|state| state == "open")
                });
            if failure && previous_failure == Some(round.saturating_sub(1)) {
                let reason = format!(
                    "design-defect:gate={gate};premise={premise};rounds={}-{}",
                    round - 1,
                    round
                );
                return Some(reason);
            }
            previous_failure = if failure { Some(round) } else { None };
        }
    }
    None
}

/// Verdict of one guarded `test` or `audit` dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhaseVerdict {
    Pass,
    Fail,
    SecurityOrProtectedPath,
    HostPending,
}

/// Branch of `Resume` that runs for a guarded phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumePhaseHandler {
    Implement,
    Fix,
    TestOrAudit,
    Converge,
}

/// Map a guarded resume phase to the `Resume` branch that handles it. Returns
/// `None` for every phase `Resume` does not handle, so the caller can fail
/// closed before it writes the coordinator.
fn resume_phase_handler(phase: &str) -> Option<ResumePhaseHandler> {
    match phase {
        "implement" => Some(ResumePhaseHandler::Implement),
        "fix" => Some(ResumePhaseHandler::Fix),
        "test" | "audit" => Some(ResumePhaseHandler::TestOrAudit),
        "converge" => Some(ResumePhaseHandler::Converge),
        _ => None,
    }
}

fn guarded_phase_dispatch(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    skip_regressions: bool,
) -> Result<(ExitCode, PhaseVerdict), String> {
    // A format resend enters the same phase again in this driver call. The
    // triage limit ends the loop, because each resend leaves one record.
    loop {
        let (code, verdict, resend) = guarded_phase_attempt(
            state,
            path,
            prompt,
            task,
            phase,
            repair,
            one_shot_route.clone(),
            custody,
            skip_regressions,
        )?;
        if !resend {
            return Ok((code, verdict));
        }
    }
}

/// The newest attempt log of a task and its terminal state.
fn latest_attempt_log(task_dir: &Path) -> (Option<String>, Option<String>) {
    let newest = fs::read_dir(task_dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|entry| {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            Some((modified, entry.path()))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path);
    let Some(log) = newest else {
        return (None, None);
    };
    let terminal_state = fs::read_to_string(&log).ok().and_then(|text| {
        text.lines().find_map(|line| {
            line.strip_prefix("terminal_state:")
                .map(|value| value.trim().to_owned())
        })
    });
    (
        Some(log.to_string_lossy().replace('\\', "/")),
        terminal_state,
    )
}

/// The receipt file of one routed `test` or `audit` dispatch.
fn routed_phase_receipt_path(
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
) -> Result<PathBuf, String> {
    let repo_root = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("coordinator path has no repository root")?;
    Ok(repo_root.join(super::dispatch::resolve_receipt_path(
        Some(prompt),
        Some(task),
        format!("{task}-{phase}.receipt.md"),
    )?))
}

/// Resend or stop a routed format failure, before the attempt close is
/// persisted. Returns `true` when the same phase is entered again.
#[allow(clippy::too_many_arguments)]
fn routed_format_action(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    attempt_id: &str,
    judgment: &PhaseJudgment,
) -> Result<bool, String> {
    use pipeline::failure_triage::{triage, FailureDisposition, FailureKind, FailureTriageInput};
    if judgment.repair_rounds_exhausted {
        state.next_action = NextAction::Blocked {
            reason: format!("format-repair-exhausted:{phase}"),
        };
        return Ok(false);
    }
    if judgment.kind != Some(FailureKind::Format) {
        return Ok(false);
    }
    let dir = resend_archive_dir(path, task, FORMAT_RESEND_KIND, phase, state.retry.attempt);
    let mut input = FailureTriageInput::of_kind(FailureKind::Format);
    input.format_resend_count = u32::try_from(resend_record_count(&dir, true)).unwrap_or(u32::MAX);
    if triage(&input) != FailureDisposition::FormatResendSameRole {
        state.next_action = NextAction::Blocked {
            reason: format!("format-repair:{phase}"),
        };
        return Ok(false);
    }
    resend_routed_phase(
        state,
        path,
        prompt,
        task,
        phase,
        attempt_id,
        FORMAT_RESEND_KIND,
        &dir,
    )?;
    Ok(true)
}

/// Redispatch or stop a routed `test` or `audit` executor failure, before the
/// attempt close is persisted. Returns `true` when the same phase is entered
/// again. An unresolvable route stops at once.
#[allow(clippy::too_many_arguments)]
fn routed_executor_action(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    attempt_id: &str,
    judgment: &PhaseJudgment,
    failure: Option<&super::dispatch::PhaseFailure>,
) -> Result<bool, String> {
    if judgment.kind != Some(pipeline::failure_triage::FailureKind::ExecutorFailure) {
        return Ok(false);
    }
    if let Some(super::dispatch::PhaseFailure::RouteUnresolvable(reason)) = failure {
        stop_unresolvable_route(state, phase, reason);
        return Ok(false);
    }
    let dir = resend_archive_dir(
        path,
        task,
        EXECUTOR_REDISPATCH_KIND,
        phase,
        state.retry.attempt,
    );
    if !executor_redispatch_allowed(resend_record_count(&dir, true)) {
        state.next_action = NextAction::Blocked {
            reason: format!("executor-failure:{phase}"),
        };
        return Ok(false);
    }
    resend_routed_phase(
        state,
        path,
        prompt,
        task,
        phase,
        attempt_id,
        EXECUTOR_REDISPATCH_KIND,
        &dir,
    )?;
    Ok(true)
}

/// Write one record, archive the rejected payload, remove the result section
/// from the prompt and resume the same phase.
#[allow(clippy::too_many_arguments)]
fn resend_routed_phase(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    attempt_id: &str,
    kind: &str,
    dir: &Path,
) -> Result<(), String> {
    let receipt = routed_phase_receipt_path(path, prompt, task, phase)?;
    let payload = fs::read(&receipt).ok();
    let (attempt_log, terminal_state) =
        latest_attempt_log(&path.parent().unwrap_or(Path::new(".")).join(task));
    write_resend_record(
        dir,
        &ResendRecord {
            attempt_id,
            kind,
            task,
            phase,
            attempt_log,
            terminal_state,
            fix_fingerprint: None,
        },
        payload.as_deref(),
    )?;
    if payload.is_some() {
        // The archive now holds the rejected payload.
        fs::remove_file(&receipt).map_err(|e| format!("rejected receipt removal failed: {e}"))?;
    }
    let text =
        fs::read_to_string(prompt).map_err(|e| format!("{phase} prompt unavailable: {e}"))?;
    if let Some(kept) = super::dispatch::remove_phase_result_section(&text, phase, task) {
        atomic_write(prompt, kept.as_bytes())
            .map_err(|e| format!("{phase} result removal failed: {e}"))?;
    }
    state.next_action = NextAction::ResumeTask {
        task_id: task.to_owned(),
        phase: phase.to_owned(),
    };
    Ok(())
}

/// One guarded `test` or `audit` attempt. The third value is `true` when a
/// format failure is resent.
#[allow(clippy::too_many_arguments)]
fn guarded_phase_attempt(
    state: &mut CoordinatorState,
    path: &Path,
    prompt: &Path,
    task: &str,
    phase: &str,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: &OperationCustody,
    skip_regressions: bool,
) -> Result<(ExitCode, PhaseVerdict, bool), String> {
    let coordinator_route_digest = one_shot_route
        .as_ref()
        .map(|binding| binding.digest().to_owned());
    let attempt_id = digest(
        format!(
            "{}:{}:{}:{}",
            task,
            phase,
            state.revision,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
        .as_bytes(),
    );
    state.phase = phase.to_string();
    state.task_id = task.to_string();
    state.retry.max_attempts = state.retry.max_attempts.max(3);
    if let Some(binding) = &one_shot_route {
        state
            .claim_attempt_routed(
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
            .map_err(|e| e.to_string())?;
    } else {
        state
            .claim_attempt(attempt_id.clone())
            .map_err(|e| e.to_string())?;
    }
    atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        .map_err(|e| format!("{phase} claim persistence failed: {e}"))?;
    state
        .bind_process(
            std::process::id(),
            dispatch::dispatch::process_birth_identity(std::process::id()),
        )
        .map_err(|e| e.to_string())?;
    atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        .map_err(|e| format!("{phase} bind persistence failed: {e}"))?;
    let mut dispatch_args = vec![
        "pipeline".into(),
        prompt.to_string_lossy().into_owned(),
        "--phase".into(),
        phase.to_string(),
        "--task".into(),
        task.to_string(),
    ];
    if state.pinned_mode.as_deref() == Some("host-subagent") {
        dispatch_args.extend(["--dispatch".into(), "host-subagent".into()]);
    }
    let mut regression_driver = super::dispatch::RegressionDriver::new(
        state
            .active_attempt
            .clone()
            .ok_or("missing driver attempt")?,
        state.revision,
    );
    regression_driver.skip_regressions = skip_regressions;
    let dispatched = super::dispatch::cmd_pipeline_inner_with_binding(
        &dispatch_args,
        repair,
        one_shot_route,
        Some(custody),
        Some(&mut regression_driver),
    );
    // The typed kind of a failed dispatch.
    let dispatch_failure = regression_driver.phase_failure().cloned();
    let published: CoordinatorState =
        serde_json::from_value(read_bounded(path)?).map_err(|e| e.to_string())?;
    if published.has_pending_host_checkpoint() {
        *state = published;
        return Ok((dispatched, PhaseVerdict::HostPending, false));
    }
    let missing_host_checkpoint = state.pinned_mode.as_deref() == Some("host-subagent");
    let judgment = judge_phase_result(
        state,
        &PhaseResultInput {
            path,
            prompt,
            task,
            phase,
            dispatched,
            missing_host_checkpoint,
            route_digest: coordinator_route_digest.as_deref(),
            mode: AttemptCloseMode::Routed,
            attempt_id: &attempt_id,
            dispatch_failure: dispatch_failure.as_ref(),
        },
    )?;
    // The record is written before the attempt close is persisted. A host
    // open that published no checkpoint resends nothing, but an unresolvable
    // route still stops at once.
    let route_stop = matches!(
        dispatch_failure,
        Some(super::dispatch::PhaseFailure::RouteUnresolvable(_))
    );
    let resend = (!missing_host_checkpoint || route_stop)
        && (routed_format_action(state, path, prompt, task, phase, &attempt_id, &judgment)?
            || routed_executor_action(
                state,
                path,
                prompt,
                task,
                phase,
                &attempt_id,
                &judgment,
                dispatch_failure.as_ref(),
            )?);
    publish_guarded_close(state, path, regression_driver, phase)?;
    if missing_host_checkpoint {
        return Err("host dispatch did not publish a checkpoint".into());
    }
    Ok((dispatched, judgment.verdict, resend))
}

/// How the judged attempt is closed. A routed attempt is still active and the
/// judgment ends it with `finish_attempt`. A consumed host checkpoint already
/// ended the attempt, so the judgment only records its evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptCloseMode {
    Routed,
    HostConsumed,
}

/// Inputs of one `test` or `audit` result judgment.
struct PhaseResultInput<'a> {
    path: &'a Path,
    prompt: &'a Path,
    task: &'a str,
    phase: &'a str,
    dispatched: ExitCode,
    missing_host_checkpoint: bool,
    route_digest: Option<&'a str>,
    mode: AttemptCloseMode,
    attempt_id: &'a str,
    /// Kind of a failed routed dispatch. A host result passes `None`.
    dispatch_failure: Option<&'a super::dispatch::PhaseFailure>,
}

/// Outcome of one judged `test` or `audit` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhaseJudgment {
    verdict: PhaseVerdict,
    /// Failure kind of a failed result. `None` for a pass, a dangerous result,
    /// a failed dispatch other than a format failure, and an unclassified result.
    kind: Option<pipeline::failure_triage::FailureKind>,
    /// An audit safety flag is set. It is read before the kind.
    safety_flag: bool,
    /// The dispatch used up the two-round format repair budget.
    repair_rounds_exhausted: bool,
}

/// Failure kind of a placed result by the fixed judgment order: `Verdict`
/// first, then `Pipeline Evidence`. A unique PASS with rejected evidence takes
/// the kind of the evidence rejection.
fn result_failure_kind(
    result: &str,
    phase: &str,
    task: &str,
) -> Option<pipeline::failure_triage::FailureKind> {
    use pipeline::failure_triage::FailureKind;
    let verdict = if phase == "test" {
        test_verdict(result)
    } else {
        audit_verdict(result)
    };
    match verdict {
        Err(error) if error.is_format() => Some(FailureKind::Format),
        Err(_) => Some(FailureKind::Semantic),
        Ok(()) => match structured_security_gate(result, phase, task) {
            Ok(_) => Some(FailureKind::Semantic),
            Err(EvidenceRejection::Format) => Some(FailureKind::Format),
            Err(EvidenceRejection::Executor) => Some(FailureKind::ExecutorFailure),
            Err(EvidenceRejection::Unclassified) => None,
        },
    }
}

/// Judge one placed `test` or `audit` result and record the outcome on the
/// coordinator. Routed and host-subagent results share this judgment, so both
/// modes have the same pass condition and the same evidence strings.
#[cfg(test)]
fn evaluate_phase_result(
    state: &mut CoordinatorState,
    input: &PhaseResultInput<'_>,
) -> Result<PhaseVerdict, String> {
    judge_phase_result(state, input).map(|judgment| judgment.verdict)
}

/// The shared judgment of `evaluate_phase_result`, with the failure kind.
fn judge_phase_result(
    state: &mut CoordinatorState,
    input: &PhaseResultInput<'_>,
) -> Result<PhaseJudgment, String> {
    let PhaseResultInput {
        path,
        prompt,
        task,
        phase,
        dispatched,
        missing_host_checkpoint,
        route_digest,
        mode,
        attempt_id,
        dispatch_failure,
    } = *input;
    let result_section = if phase == "test" {
        "Test Results"
    } else {
        "Review Results"
    };
    let text = fs::read_to_string(prompt)
        .map_err(|e| format!("{phase} result prompt unavailable: {e}"))?;
    let result = task_result(&text, result_section, task).unwrap_or_default();
    // A rejected writeback leaves no result section in the prompt. The safety
    // flags of the rejected payload still precede the failure kind.
    let rejected = match dispatch_failure {
        Some(
            super::dispatch::PhaseFailure::Format
            | super::dispatch::PhaseFailure::RepairRoundsExhausted,
        ) => routed_phase_receipt_path(path, prompt, task, phase)
            .ok()
            .and_then(|receipt| fs::read_to_string(receipt).ok()),
        _ => None,
    };
    let safety_status =
        structured_security_gate(rejected.as_deref().unwrap_or(&result), phase, task);
    let repo_root = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("coordinator path has no repository root")?;
    let design_defect_reason = (phase == "audit")
        .then(|| repeated_repair_failure(&text, task, repo_root))
        .flatten();
    let safety_stop = phase == "audit"
        && safety_status.is_ok_and(|status| {
            status.security_failed
                || status.requires_out_of_allowlist_fix
                || status.high_or_critical_finding_open
        });
    let dangerous = safety_stop || design_defect_reason.is_some();
    // A reported pass without engine evidence is a self-reported result and stays NotRun.
    let claims_pass = result
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Verdict"))
        .any(|value| value.eq_ignore_ascii_case("PASS") || value.eq_ignore_ascii_case("NotRun"));
    let not_run = (phase == "test" && claims_pass)
        .then(|| {
            super::converge_check::consumer_task_evidence(repo_root, prompt, &text, task).err()
        })
        .flatten();
    if let Some(reason) = &not_run {
        eprintln!(
            "gal pipeline: task {task}: {}",
            super::converge_check::consumer_not_run_summary(reason)
        );
    }
    let passed = !missing_host_checkpoint
        && dispatched == ExitCode::Success
        && if phase == "test" {
            not_run.is_none()
                && test_verdict(&result).is_ok()
                && safety_status.is_ok_and(|status| {
                    !status.security_failed
                        && !status.requires_out_of_allowlist_fix
                        && !status.high_or_critical_finding_open
                })
        } else {
            audit_verdict(&result).is_ok()
                && safety_status.is_ok_and(|status| {
                    !status.security_failed
                        && !status.requires_out_of_allowlist_fix
                        && !status.high_or_critical_finding_open
                })
        };
    let route_suffix = route_digest
        .map(|digest| format!(";route_digest={digest}"))
        .unwrap_or_default();
    let evidence = format!(
        "{phase}-dispatch:{dispatched:?};verdict:{}{route_suffix}",
        if passed {
            "pass"
        } else if dangerous {
            "security-or-protected-path"
        } else if not_run.is_some() {
            "not-run"
        } else {
            "fail"
        },
    );
    match mode {
        AttemptCloseMode::Routed => {
            state
                .finish_attempt(attempt_id, Some(evidence))
                .map_err(|e| e.to_string())?;
        }
        AttemptCloseMode::HostConsumed => {
            state.last_verified_evidence = Some(evidence);
        }
    }
    let verdict = if dangerous {
        PhaseVerdict::SecurityOrProtectedPath
    } else if passed {
        PhaseVerdict::Pass
    } else {
        PhaseVerdict::Fail
    };
    let kind = if passed || dangerous {
        None
    } else if let Some(failure) = dispatch_failure {
        // A failed dispatch carries its own kind.
        match failure {
            super::dispatch::PhaseFailure::Format => {
                Some(pipeline::failure_triage::FailureKind::Format)
            }
            super::dispatch::PhaseFailure::Executor
            | super::dispatch::PhaseFailure::RouteUnresolvable(_) => {
                Some(pipeline::failure_triage::FailureKind::ExecutorFailure)
            }
            _ => None,
        }
    } else if missing_host_checkpoint || dispatched != ExitCode::Success {
        None
    } else {
        result_failure_kind(&result, phase, task)
    };
    let repair_rounds_exhausted = !passed
        && !dangerous
        && matches!(
            dispatch_failure,
            Some(super::dispatch::PhaseFailure::RepairRoundsExhausted)
        );
    let format_failure = kind == Some(pipeline::failure_triage::FailureKind::Format);
    let executor_failure = kind == Some(pipeline::failure_triage::FailureKind::ExecutorFailure);
    if dangerous {
        if safety_stop {
            state.next_action = NextAction::Blocked {
                reason: "security-or-protected-path-finding".into(),
            };
        } else if let Some(reason) = design_defect_reason {
            let event = state
                .bind_design_stop(reason)
                .map_err(|error| error.to_string())?;
            state
                .record_design_stop(event)
                .map_err(|error| error.to_string())?;
        }
    } else if passed {
        state.last_verified_evidence = Some(format!("{phase}-verdict:pass{route_suffix}"));
    } else if !format_failure && !executor_failure && !repair_rounds_exhausted {
        // A format failure, an executor failure and an exhausted repair budget
        // consume no attempt. The caller resends, redispatches or stops.
        state.record_retry(format!("{phase}-verdict-failed"));
    }
    Ok(PhaseJudgment {
        verdict,
        kind,
        safety_flag: safety_stop,
        repair_rounds_exhausted,
    })
}

/// The phases one guarded `test` or `audit` resume dispatches in order.
fn guarded_phase_list(phase: &str, audit_required: bool) -> Vec<&'static str> {
    match (phase, audit_required) {
        ("test", true) => vec!["test", "audit"],
        ("test", false) => vec!["test"],
        _ => vec!["audit"],
    }
}

/// The action that follows a passing `test` or `audit` judgment: a passing
/// TEST moves on to AUDIT when the task needs it and to convergence otherwise,
/// and a passing AUDIT moves on to convergence.
fn next_action_after_pass(task: &str, phase: &str, audit_required: bool) -> Option<NextAction> {
    match phase {
        "test" if audit_required => Some(NextAction::ResumeTask {
            task_id: task.to_string(),
            phase: "audit".into(),
        }),
        "test" | "audit" => Some(NextAction::StartTask {
            task_id: task.to_string(),
            phase: "converge".into(),
        }),
        _ => None,
    }
}

/// Apply the routed follow-up of a judged host result to the coordinator: a
/// pass advances past the judged phase, and a scheduled retry goes to fix
/// mode, the same as the routed segment loop.
fn host_judgment_follow_up(
    state: &mut CoordinatorState,
    task: &str,
    phase: &str,
    verdict: PhaseVerdict,
    audit_required: bool,
) {
    match verdict {
        PhaseVerdict::Pass => {
            if let Some(action) = next_action_after_pass(task, phase, audit_required) {
                if matches!(&action, NextAction::StartTask { phase, .. } if phase == "converge") {
                    state.phase = "converge".into();
                }
                state.next_action = action;
            }
        }
        _ => {
            if let NextAction::RetryTask {
                task_id, attempt, ..
            } = state.next_action.clone()
            {
                state.next_action = NextAction::RetryTask {
                    task_id,
                    phase: "fix".into(),
                    attempt,
                };
            }
        }
    }
}

/// Consume a host checkpoint and judge its result as one step. The consume
/// step ends the host attempt, the judge step records the outcome, and the
/// persistence callback runs exactly once with both applied, so a consumed
/// but not yet judged state never reaches disk.
fn host_consume_then_judge(
    state: &mut CoordinatorState,
    consume: impl FnOnce(&mut CoordinatorState) -> Result<(), String>,
    judge: impl FnOnce(&mut CoordinatorState) -> Result<Option<PhaseVerdict>, String>,
    mut persist: impl FnMut(&CoordinatorState) -> Result<(), String>,
) -> Result<Option<PhaseVerdict>, String> {
    consume(state)?;
    let verdict = judge(state)?;
    persist(state)?;
    Ok(verdict)
}

/// Close one guarded phase. The regression terminal records are published
/// first, with the revision the coordinator is about to hold, and the
/// coordinator write that retires the driver envelope follows. An owner that
/// stops between the two leaves an open envelope next to complete terminal
/// records, which is the state explicit recovery accepts. A failed terminal
/// publication returns before the coordinator write, so the envelope stays open.
pub(super) fn publish_guarded_close(
    state: &CoordinatorState,
    path: &Path,
    regression_driver: super::dispatch::RegressionDriver,
    phase: &str,
) -> Result<(), String> {
    regression_driver.close(state.revision)?;
    #[cfg(test)]
    super::dispatch::recovery_stage("regression terminal published")?;
    atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        .map_err(|e| format!("{phase} terminal persistence failed: {e}"))
}

/// Keep the task's retry handoff in step with one guarded `test` or `audit`
/// verdict. A failed verdict that schedules a retry or exhausts the ceiling
/// opens or refreshes that origin's block. A passing verdict resolves it. A
/// security or Protected Path stop writes nothing.
fn sync_retry_handoff(
    state: &CoordinatorState,
    prompt: &Path,
    task: &str,
    phase: &str,
    verdict: PhaseVerdict,
) -> Result<(), String> {
    let origin = if phase == "test" { "TEST" } else { "AUDIT" };
    let text = fs::read_to_string(prompt)
        .map_err(|e| format!("{phase} handoff prompt unavailable: {e}"))?;
    let exhausted = matches!(
        &state.next_action,
        NextAction::Blocked { reason } if reason == "retry-limit-exhausted"
    );
    let retrying = matches!(state.next_action, NextAction::RetryTask { .. });
    let updated = match verdict {
        PhaseVerdict::Fail if retrying || exhausted => {
            let worktree = super::pipeline_execution::current_worktree_root()
                .map_err(|e| format!("repository path unavailable: {e}"))?;
            let head = super::dispatch::host_head(&worktree)?;
            let date: String = gal_foundation::time::now_timestamp()
                .chars()
                .take(10)
                .collect();
            write_retry_handoff(
                &text,
                task,
                origin,
                &format!("{phase}-verdict-failed"),
                &date,
                &head,
            )
        }
        PhaseVerdict::Pass => resolve_retry_handoff(
            &text,
            task,
            origin,
            &format!("Cleared by a passing {origin} verdict."),
        ),
        _ => return Ok(()),
    };
    if updated != text {
        atomic_write(prompt, updated.as_bytes())
            .map_err(|e| format!("{phase} handoff persistence failed: {e}"))?;
    }
    Ok(())
}

fn split_lines(prompt: &str) -> Vec<String> {
    prompt.lines().map(str::to_string).collect()
}

/// Join lines with the prompt's own line ending so a CRLF file stays CRLF.
fn render_lines(lines: &[String], original: &str) -> String {
    let eol = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = lines.join(eol);
    if original.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

fn retry_handoff_heading(task: &str, origin: &str) -> String {
    format!("#### Retry Handoff — {task} / {origin}")
}

/// Replace ASCII and full-width semicolons outside backtick code spans with
/// periods. Text inside a code span is returned unchanged.
pub(crate) fn clean_prompt_prose(text: &str) -> String {
    let mut in_code = false;
    text.chars()
        .map(|ch| match ch {
            '`' => {
                in_code = !in_code;
                ch
            }
            ';' | '\u{FF1B}' if !in_code => '.',
            _ => ch,
        })
        .collect()
}

/// Half-open line range of the `### Handoff Notes` body under `## Status`.
fn handoff_notes_range(lines: &[String]) -> Option<(usize, usize)> {
    let status = lines.iter().position(|line| line.trim() == "## Status")?;
    let status_end = (status + 1..lines.len())
        .find(|&i| lines[i].starts_with("## "))
        .unwrap_or(lines.len());
    let heading = (status + 1..status_end).find(|&i| lines[i].trim() == "### Handoff Notes")?;
    let start = heading + 1;
    let end = (start..status_end)
        .find(|&i| lines[i].starts_with("### ") || lines[i].starts_with("## "))
        .unwrap_or(status_end);
    Some((start, end))
}

/// Add `## Status > ### Handoff Notes` when the prompt does not have it.
fn create_handoff_notes(lines: &mut Vec<String>) {
    let Some(status) = lines.iter().position(|line| line.trim() == "## Status") else {
        if lines.last().is_some_and(|line| !line.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.extend(["## Status", "", "### Handoff Notes", ""].map(String::from));
        return;
    };
    let at = (status + 1..lines.len())
        .find(|&i| lines[i].starts_with("## "))
        .unwrap_or(lines.len());
    let mut insert = Vec::new();
    if at > 0 && !lines[at - 1].trim().is_empty() {
        insert.push(String::new());
    }
    insert.extend(["### Handoff Notes".to_string(), String::new()]);
    lines.splice(at..at, insert);
}

/// Line range of the OPEN block headed `heading` inside the notes range, as
/// (heading line, end-exclusive block end). Resolved history is skipped.
fn open_handoff_block(
    lines: &[String],
    notes: (usize, usize),
    heading: &str,
) -> Option<(usize, usize)> {
    let (start, end) = notes;
    (start..end)
        .filter(|&i| lines[i].trim() == heading)
        .map(|i| {
            let block_end = (i + 1..end)
                .find(|&j| lines[j].trim_start().starts_with("#### "))
                .unwrap_or(end);
            (i, block_end)
        })
        .find(|&(i, block_end)| {
            lines[i + 1..block_end]
                .iter()
                .any(|line| line.trim() == "- Status: OPEN")
        })
}

fn is_attempt_line(line: &str) -> bool {
    line.trim_start()
        .split_once(". ")
        .is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

fn attempt_lines(
    number: usize,
    date: &str,
    origin: &str,
    failure: &str,
    head: &str,
) -> Vec<String> {
    let failure = clean_prompt_prose(failure);
    vec![
        format!("  {number}. {date} — {origin} verdict failed ({failure})."),
        "     - Result: Failed verdict recorded at this commit. No fix commit yet.".into(),
        format!(
            "     - Validation: guarded {} phase verdict: fail",
            origin.to_ascii_lowercase()
        ),
        format!("     - Commit: {head}"),
    ]
}

/// Open a retry handoff for a failed `origin` verdict, or append an attempt to
/// the OPEN block of the same origin. Fields follow `handoff-notes.md`.
/// Returns the updated prompt text.
fn write_retry_handoff(
    prompt: &str,
    task: &str,
    origin: &str,
    failure: &str,
    date: &str,
    head: &str,
) -> String {
    let mut lines = split_lines(prompt);
    if handoff_notes_range(&lines).is_none() {
        create_handoff_notes(&mut lines);
    }
    if let Some((start, end)) = handoff_notes_range(&lines) {
        let placeholders: Vec<usize> = (start..end)
            .filter(|&i| lines[i].trim() == "None.")
            .collect();
        for index in placeholders.into_iter().rev() {
            lines.remove(index);
        }
    }
    let (start, end) = handoff_notes_range(&lines).expect("handoff notes exist after creation");
    let heading = retry_handoff_heading(task, origin);
    let problem = clean_prompt_prose(&format!("{origin} verdict failed ({failure})."));
    match open_handoff_block(&lines, (start, end), &heading) {
        Some((index, block_end)) => {
            if let Some(problem_line) =
                (index + 1..block_end).find(|&i| lines[i].trim_start().starts_with("- Problem:"))
            {
                lines[problem_line] = format!("- Problem: {problem}");
            }
            let number = (index + 1..block_end)
                .filter(|&i| is_attempt_line(&lines[i]))
                .count()
                + 1;
            let insert_at = (index + 1..block_end)
                .find(|&i| lines[i].trim_start().starts_with("- Next human step:"))
                .unwrap_or(block_end);
            lines.splice(
                insert_at..insert_at,
                attempt_lines(number, date, origin, failure, head),
            );
        }
        None => {
            let (test_evidence, review_evidence, evidence_section) = if origin == "TEST" {
                (
                    format!("`## Test Results` > `### [{task}]`"),
                    "not-applicable".to_string(),
                    "## Test Results",
                )
            } else {
                (
                    "not-applicable".to_string(),
                    format!("`## Review Results` > `### [{task}]`"),
                    "## Review Results",
                )
            };
            let mut block = Vec::new();
            if end > 0 && !lines[end - 1].trim().is_empty() {
                block.push(String::new());
            }
            block.push(heading);
            block.push(String::new());
            block.push("- Status: OPEN".into());
            block.push(format!("- Problem: {problem}"));
            block.push("- Evidence:".into());
            block.push(format!("  - Test Results: {test_evidence}"));
            block.push(format!("  - Review Results: {review_evidence}"));
            block.push("  - Security Review: not-applicable".into());
            block.push("- Attempts:".into());
            block.extend(attempt_lines(1, date, origin, failure, head));
            block.push(format!(
                "- Next human step: Fix executor: repair the failures recorded in `{evidence_section}` > `### [{task}]` and change only the files on the task allowlist."
            ));
            if end < lines.len() {
                block.push(String::new());
            }
            lines.splice(end..end, block);
        }
    }
    render_lines(&lines, prompt)
}

/// Mark the OPEN block for `task` and `origin` as RESOLVED and replace its next
/// human step with `confirmation`. Returns the prompt unchanged when no such
/// block is open.
fn resolve_retry_handoff(prompt: &str, task: &str, origin: &str, confirmation: &str) -> String {
    let mut lines = split_lines(prompt);
    let Some(notes) = handoff_notes_range(&lines) else {
        return prompt.to_string();
    };
    let heading = retry_handoff_heading(task, origin);
    let Some((index, block_end)) = open_handoff_block(&lines, notes, &heading) else {
        return prompt.to_string();
    };
    let confirmation = clean_prompt_prose(confirmation);
    for line in &mut lines[index + 1..block_end] {
        if line.trim() == "- Status: OPEN" {
            *line = "- Status: RESOLVED".into();
        } else if line.trim_start().starts_with("- Next human step:") {
            *line = format!("- Next human step: {confirmation}");
        }
    }
    render_lines(&lines, prompt)
}

pub(super) fn recovery_owner_alive(owner: &serde_json::Value) -> bool {
    #[cfg(test)]
    if std::env::var_os("GAL_TEST_RECOVERY_OWNER_ALIVE").is_some() {
        static OBSERVATIONS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        return OBSERVATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
    }
    let Some(pid) = owner["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
    else {
        return false;
    };
    recovery_owner_observed_alive(
        owner["process_birth"].as_str(),
        dispatch::dispatch::process_birth_identity(pid).as_deref(),
    )
}

fn recovery_owner_observed_alive(recorded: Option<&str>, observed: Option<&str>) -> bool {
    matches!((recorded, observed), (Some(a), Some(b)) if !a.is_empty() && a == b)
}

fn process_is_running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(target_os = "windows")]
    {
        let _ = pid;
        false
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = pid;
        false
    }
}

fn repo_snapshot(root: &str) -> Result<(String, String), String> {
    let head = std::process::Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| e.to_string())?;
    if !head.status.success() {
        return Err("git rev-parse HEAD failed".into());
    }
    let head = String::from_utf8(head.stdout)
        .map_err(|e| e.to_string())?
        .trim()
        .to_string();
    let diff = std::process::Command::new("git")
        .current_dir(root)
        .args(["diff", "--binary", "HEAD"])
        .output()
        .map_err(|e| e.to_string())?;
    if !diff.status.success() {
        return Err("git diff HEAD failed".into());
    }
    Ok((head, digest(&diff.stdout)))
}

pub(crate) struct OperationCustody {
    _lock: EntryLock,
}

impl super::usage_capture::HoldsCustody for OperationCustody {}

impl OperationCustody {
    pub(crate) fn acquire(worktree: &Path, scope: &str) -> Result<Self, String> {
        let worktree = fs::canonicalize(worktree).map_err(|e| e.to_string())?;
        let worktree = super::pipeline_execution::resolve_worktree_root(&worktree);
        if scope.is_empty()
            || scope.starts_with('.')
            || !scope
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err("invalid operation custody scope".into());
        }
        let root = worktree.join(".dev/pipeline").join(scope);
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        EntryLock::acquire(root.join(".operation-custody"))
            .map(|lock| Self { _lock: lock })
            .map_err(|e| format!("operation custody unavailable: {e}"))
    }
}

pub(super) struct EntryLock(PathBuf);
impl EntryLock {
    pub(super) fn acquire(path: PathBuf) -> std::io::Result<Self> {
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for EntryLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn path_matches(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_start_matches("//?/").to_string();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

fn read_grant_stores(plugin: &Path, control: &Path) -> Result<(Value, Value), String> {
    let grant = read_bounded(&plugin.join("ready-grant.json"))
        .map_err(|_| "host-continuation-not-ready: ready grant missing or invalid")?;
    let record = read_bounded(control)
        .map_err(|_| "host-continuation-not-ready: control grant missing or invalid")?;
    Ok((grant, record))
}

fn consume_grant(
    plugin: &Path,
    control: &Path,
    expected_worktree: &str,
    expected_prompt_hash: &str,
) -> Result<String, String> {
    let lock_path = control
        .parent()
        .ok_or("grant control path has no parent")?
        .join(".entry-lock");
    let _lock = EntryLock::acquire(lock_path)
        .map_err(|e| format!("host-continuation-not-ready: grant lock unavailable: {e}"))?;
    let (mut grant, mut record) = read_grant_stores(plugin, control)?;
    if grant.get("state").and_then(Value::as_str) != Some("ReadyGrant") {
        return Err("host-continuation-not-ready: grant is stale or already consumed".into());
    }
    let binding = grant
        .get("binding")
        .ok_or("host-continuation-not-ready: grant binding missing")?;
    let rec_worktree = record
        .get("worktree")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let binding_worktree = binding
        .get("worktree")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !path_matches(rec_worktree, expected_worktree)
        || grant.get("presented_turn_id") != binding.get("turn_id")
        || record.get("binding").is_some_and(|v| v != binding)
        || record.get("turn_id").and_then(Value::as_str).is_none()
        || record.get("nonce_digest").and_then(Value::as_str).is_none()
        || !path_matches(binding_worktree, expected_worktree)
        || record.get("prompt_hash").and_then(Value::as_str) != Some(expected_prompt_hash)
        || binding.get("prompt_hash").and_then(Value::as_str) != Some(expected_prompt_hash)
        || record.get("prompt_hash") != binding.get("prompt_hash")
        || record.get("session_id") != binding.get("session_id")
        || record.get("turn_id") != binding.get("turn_id")
        || record.get("generation") != binding.get("generation")
        || record.get("handler_digest") != binding.get("handler_digest")
        || grant
            .get("expires")
            .and_then(Value::as_u64)
            .is_none_or(|t| {
                t < SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            })
    {
        return Err("host-continuation-not-ready: grant binding mismatch or expiry".into());
    }
    let activation = digest(&serde_json::to_vec(&record).map_err(|e| e.to_string())?);
    grant["state"] = json!("Consumed");
    atomic_write(
        &plugin.join("ready-grant.json"),
        &serde_json::to_vec(&grant).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("grant consumption failed: {e}"))?;
    record["state"] = json!("Consumed");
    atomic_write(
        control,
        &serde_json::to_vec(&record).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("grant control consumption failed: {e}"))?;
    Ok(activation)
}

/// Build the coordinator execution binding the guarded entry persists, in the
/// same path form that receipt writers and verifiers compare against.
pub(crate) fn coordinator_execution_binding(
    plan_scope: &str,
    worktree: &Path,
    executable: &Path,
) -> Result<ExecutionBinding, String> {
    let executable_sha256 = fs::read(executable)
        .map(|bytes| digest(&bytes))
        .map_err(|error| format!("executable hash failed: {error}"))?;
    Ok(ExecutionBinding {
        version: ExecutionBinding::VERSION,
        binding_scope: format!("coordinator:{plan_scope}"),
        worktree_root: super::pipeline_execution::binding_path_text(worktree),
        executable_path: super::pipeline_execution::binding_path_text(executable),
        executable_sha256,
    })
}

fn start_guarded_pipeline_observation(
    parsed: &EntryArgs,
    repo: &Path,
) -> Option<super::report_capture::PipelineObservation> {
    let text = fs::read_to_string(&parsed.prompt).unwrap_or_default();
    let task = parsed.task.clone().or_else(|| {
        super::finalize_check::task_checkbox_projection(&text)
            .unchecked
            .into_iter()
            .next()
    });
    super::report_capture::PipelineObservation::start(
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
fn observation_request(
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

fn require_supported_recovery_contract(args: &EntryArgs) -> Result<(), String> {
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

fn read_guarded_prompt(prompt: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    let canonical_prompt =
        fs::canonicalize(prompt).map_err(|error| format!("prompt unavailable: {error}"))?;
    let prompt_bytes =
        fs::read(&canonical_prompt).map_err(|error| format!("prompt unavailable: {error}"))?;
    Ok((canonical_prompt, prompt_bytes))
}

pub(crate) fn cmd_guarded_pipeline_entry_inner(
    args: &[String],
    repair: &mut Option<super::format_repair::RepairInvocation>,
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
        let worktree =
            match super::pipeline_execution::current_worktree_root().and_then(fs::canonicalize) {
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
    let worktree = super::pipeline_execution::current_worktree_root().ok();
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
                    || super::usage::git_common_dir_in(repo)
                        .ok()
                        .is_some_and(|common| {
                            !matches!(
                                super::report_capture::resolve_run(
                                    &common,
                                    &root.join("preflight.receipt.md"),
                                ),
                                super::report_capture::RunAssociation::None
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
            if let (Some(outcome), super::report_capture::RunAssociation::Bound(run)) =
                (final_outcome(action.as_ref(), decided), association)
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
fn preflight_fails_only_prompt_size(receipt: &str) -> bool {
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
fn final_outcome(action: Option<&NextAction>, decided: bool) -> Option<&'static str> {
    match action {
        Some(NextAction::Complete) => Some("goal-verified"),
        _ => usage_stop_reason(action).filter(|stop| decided && *stop == "design-defect"),
    }
}

/// Saves the terminal record after the last observation, only when a handback check of the same
/// run already wrote the receipt of the same decision. Otherwise the handback check records it, so
/// the evidence cutoff never precedes that receipt. Nothing is archived or removed here.
fn record_final_outcome(repo: &Path, prompt: &Path, run: &str, outcome: &str) {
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
                && super::report_capture::handback_observed(repo, run, &text)
                    .is_ok_and(|observed| observed)
        });
    if !ready {
        println!("terminal_record: deferred to pipeline-handback-check");
        println!("run_id: {run}");
        return;
    }
    if let Err(error) = super::report_capture::record_pipeline_terminal(repo, prompt, run, outcome)
    {
        eprintln!("pipeline terminal record failed: {error}");
        eprintln!("run_id: {run}");
        eprintln!("retry: gal pipeline-handback-check {}", prompt.display());
        return;
    }
    let identity = super::report_capture::ArchiveIdentity::Run(run.to_owned());
    if super::report_capture::verify_run_archive(repo, &identity).is_err() {
        println!("terminal_record: saved without an evidence ZIP");
        println!(
            "retry: gal finalize-check {} --archive --boundary pipeline-terminal --run {run}",
            prompt.display()
        );
    }
}

/// What a coordinator `Blocked` reason means for the pipeline operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockedReason {
    /// Continuing needs a human or orchestrator decision. Carries the usage stop reason.
    Stops(&'static str),
    /// The flow continues on its own, so the operation stays open.
    Checkpoint,
    /// Not classified. The operation stays open.
    Unlisted,
}

/// A coordinator stop prefix maps through the shared handback table.
fn classify_blocked_reason(reason: &str) -> BlockedReason {
    if let Some(token) = super::pipeline_handback_check::blocked_reason_stop_token(reason) {
        return if token == "format-repair" {
            BlockedReason::Checkpoint
        } else {
            BlockedReason::Stops(token)
        };
    }
    match reason {
        "retry-limit-exhausted" => BlockedReason::Stops("retry-ceiling"),
        "security-or-protected-path-finding" => BlockedReason::Stops("security-protected-path"),
        super::pipeline_handback_check::PROMPT_SIZE_REASON => {
            BlockedReason::Stops(super::pipeline_handback_check::PROMPT_SIZE_REASON)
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
fn usage_stop_reason(action: Option<&NextAction>) -> Option<&'static str> {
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
fn embed_entry_receipt(binding: &mut Value, path: &Path, receipt: &str) {
    binding["receipt_path"] = json!(path.to_string_lossy());
    binding["receipt_sha256"] = json!(digest(receipt.as_bytes()));
    binding["receipt_text"] = json!(receipt);
}

fn guarded_pipeline_entry(
    parsed: EntryArgs,
    repair: &mut Option<super::format_repair::RepairInvocation>,
    observation: &mut Option<super::report_capture::PipelineObservation>,
    custody: Option<&OperationCustody>,
) -> ExitCode {
    let (canonical_prompt, prompt_bytes) = match read_guarded_prompt(&parsed.prompt) {
        Ok(prompt) => prompt,
        Err(error) => return fail(error),
    };
    let mut prompt_hash = digest(&prompt_bytes);
    let worktree_canon =
        match super::pipeline_execution::current_worktree_root().and_then(fs::canonicalize) {
            Ok(p) => p,
            Err(e) => return fail(format!("worktree unavailable: {e}")),
        };
    let worktree = super::pipeline_execution::binding_path_text(&worktree_canon);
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
            match super::finalize_check::task_checkbox_projection(&prompt_text)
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
    if let Some(super::report_capture::RunAssociation::Bound(run)) =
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
        if let Err(e) = super::report_capture::recover_run_journal(&journal) {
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
    let preflight = super::pipeline_preflight::cmd_pipeline_preflight_observed(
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
    if let Ok(pin) = super::pipeline_preflight::read_pin(&canonical_prompt) {
        if pin.dispatch_mode == super::pipeline_preflight::DispatchMode::HostSubagent {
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
pub(super) fn recovery_fixture_request_digest(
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
pub(super) fn verify_recovery_fixture(root: &Path, evidence: &str, attempt: &str, task: &str) {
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

#[cfg(test)]
mod tests {
    #[test]
    fn historical_source_versions() {
        let receipt = "run_id: entry-run\noverall: pass\n";
        let mut binding = serde_json::json!({"head":"base"});
        super::embed_entry_receipt(
            &mut binding,
            std::path::Path::new("preflight.receipt.md"),
            receipt,
        );
        assert_eq!(binding["receipt_text"], receipt);
        assert_eq!(binding["receipt_path"], "preflight.receipt.md");
        assert_eq!(binding["receipt_sha256"], super::digest(receipt.as_bytes()));
        assert_eq!(binding["head"], "base");
    }
    #[test]
    fn recovery_successor_attempt_must_be_unused() {
        let root = tempfile::tempdir().unwrap();
        assert!(super::ensure_successor_attempt_unused(root.path(), "candidate").is_ok());
        std::fs::create_dir(root.path().join("candidate")).unwrap();
        assert!(super::ensure_successor_attempt_unused(root.path(), "candidate").is_err());
    }
    #[test]
    fn recovery_without_coordinator_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let error = super::read_recovery_investigation_in(
            root.path(),
            std::path::Path::new("fixture.prompt.md"),
            "missing",
            "attempt",
            "test",
            None,
        )
        .unwrap_err();
        assert!(
            error.contains("recovery coordinator unavailable"),
            "{error}"
        );
        assert!(!root.path().join(".dev").exists());
    }

    #[test]
    fn recovery_options_reject_incomplete_and_mixed_requests() {
        let cases: &[&[&str]] = &[
            &["--recover-attempt", "attempt"],
            &["--recovery-evidence", "evidence"],
            &["--recover-attempt", "", "--recovery-evidence", "evidence"],
            &[
                "--recover-attempt",
                "attempt",
                "--recover-attempt",
                "other",
                "--recovery-evidence",
                "evidence",
            ],
            &[
                "--recover-attempt",
                "attempt",
                "--recovery-evidence",
                "evidence",
                "--phase",
                "audit",
            ],
            &[
                "--recover-attempt",
                "attempt",
                "--recovery-evidence",
                "evidence",
                "--phase",
                "implement",
            ],
            &[
                "--recover-attempt",
                "attempt",
                "--recovery-evidence",
                "evidence",
                "--phase",
                "test",
                "--resume",
            ],
        ];
        for case in cases {
            let mut args = vec!["pipeline".to_string(), "plan.prompt.md".to_string()];
            args.extend(case.iter().map(|s| s.to_string()));
            assert!(super::parse(&args).is_err(), "{case:?}");
        }
    }

    #[test]
    fn recovery_investigation_checks_schema_and_paths() {
        use std::{fs, path::Path};
        let dir = tempfile::tempdir().unwrap();
        let canonical_root = fs::canonicalize(dir.path()).unwrap();
        let root = canonical_root.as_path();
        assert!(std::process::Command::new("git")
            .current_dir(root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial"
            ])
            .status()
            .unwrap()
            .success());
        let evidence = ".dev/pipeline/plan/task/recovery/attempt.json";
        let mut state =
            pipeline::coordinator::CoordinatorState::new_legacy("plan", "prompt", "task", "test");
        state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
            version: 1,
            run_id: "run".into(),
            canonical_worktree: "root".into(),
            plan_scope: "plan".into(),
            host_session: None,
            host_window: None,
        });
        state.execution_binding = Some(pipeline::coordinator::ExecutionBinding {
            version: 1,
            binding_scope: "scope".into(),
            worktree_root: "root".into(),
            executable_path: "exe".into(),
            executable_sha256: "hash".into(),
        });
        let state_path = root.join(".dev/pipeline/plan/coordinator.json");
        fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        fs::write(state_path, serde_json::to_vec(&state).unwrap()).unwrap();
        let binding = serde_json::json!({"schema_version":1,"canonical_worktree":"root","canonical_prompt_path":"prompt","plan_scope":"plan","run_id":"run","task_id":"task","phase":"test","commit":"commit","prompt_sha256":"prompt","execution_binding_sha256":"binding","baseline_sha256":"baseline","authority":{"kind":"regression","argv":[],"acceptance_sha256":"hash"}});
        let key = super::super::dispatch::operation_key(&binding).unwrap();
        let runtime = format!(".dev/pipeline/plan/task/operations/{key}/attempt/claim.json");
        let claim = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":"attempt","original_lineage_id":"attempt","predecessor_attempt_id":null,"owner":{"pid":1,"process_birth":null},"driver_attempt":null,"coordinator_revision":null});
        fs::create_dir_all(root.join(evidence).parent().unwrap()).unwrap();
        fs::create_dir_all(root.join(&runtime).parent().unwrap()).unwrap();
        let claim_bytes = serde_json::to_vec(&claim).unwrap();
        fs::write(root.join(&runtime), &claim_bytes).unwrap();
        let value = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":"attempt","expected_revision":7,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":runtime,"sha256":super::digest(&claim_bytes)}]});
        let check = || {
            super::read_recovery_investigation_in(
                root,
                Path::new("plan.prompt.md"),
                evidence,
                "attempt",
                "test",
                Some("task"),
            )
        };
        fs::write(root.join(evidence), value.to_string()).unwrap();
        let request = check().unwrap().request;
        assert_eq!(request.expected_revision, 7);
        assert_eq!(
            request.recovery_evidence_sha256,
            super::digest(value.to_string().as_bytes())
        );
        assert_eq!(request.prompt_sha256, state.prompt_sha256);
        assert_eq!(
            request.execution_binding_sha256,
            state.execution_binding.as_ref().unwrap().digest().unwrap()
        );
        for (field, replacement) in [
            ("schema_version", serde_json::json!(2)),
            ("record_kind", serde_json::json!("wrong")),
            ("reason", serde_json::json!("  ")),
            ("refs", serde_json::json!([])),
            ("binding_digest", serde_json::json!("wrong")),
            ("unexpected", serde_json::json!(true)),
        ] {
            let mut invalid = value.clone();
            invalid[field] = replacement;
            fs::write(root.join(evidence), invalid.to_string()).unwrap();
            assert!(check().is_err(), "{field}");
        }
        for field in [
            "schema_version",
            "record_kind",
            "predecessor_attempt_id",
            "expected_revision",
            "operation_key",
            "binding_digest",
            "reason",
            "refs",
        ] {
            let mut invalid = value.clone();
            invalid.as_object_mut().unwrap().remove(field);
            fs::write(root.join(evidence), invalid.to_string()).unwrap();
            assert!(check().is_err(), "missing {field}");
        }
        for (field, replacement) in [
            ("kind", "unknown"),
            ("path", "../escape"),
            ("path", "/absolute"),
            ("path", ".dev/pipeline/plan/task/recovery/attempt.json"),
            ("sha256", "invalid"),
        ] {
            let mut invalid = value.clone();
            invalid["refs"][0][field] = replacement.into();
            fs::write(root.join(evidence), invalid.to_string()).unwrap();
            assert!(check().is_err(), "ref {field}: {replacement}");
        }
        fs::write(root.join(evidence), value.to_string()).unwrap();
        assert!(super::read_recovery_investigation_in(
            root,
            Path::new("plan.prompt.md"),
            &runtime,
            "attempt",
            "test",
            Some("task")
        )
        .is_err());
        #[cfg(unix)]
        {
            let target = root.join("claim-target");
            fs::rename(root.join(&runtime), &target).unwrap();
            std::os::unix::fs::symlink(&target, root.join(&runtime)).unwrap();
            assert!(check().is_err());
        }
        #[cfg(windows)]
        {
            let target = root.join("claim-target");
            fs::copy(root.join(&runtime), &target).unwrap();
            let link = root.join("linked-claim");
            if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
                fs::remove_file(root.join(&runtime)).unwrap();
                fs::rename(&link, root.join(&runtime)).unwrap();
                assert!(check().is_err());
            }
        }
        fs::write(
            root.join(evidence),
            b"{\"schema_version\":1,\"schema_version\":1}",
        )
        .unwrap();
        assert!(check().is_err());
        fs::write(root.join(evidence), b"{").unwrap();
        assert!(check().is_err());
    }

    #[test]
    fn recovery_fix_request_names_the_dispatch_phase_of_the_fix_coordinator_phase() {
        use std::{fs, path::Path};
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial"
            ])
            .status()
            .unwrap()
            .success());
        let task = format!("{}-{:02}", 'T', 1);
        let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
            "plan",
            "prompt",
            task.as_str(),
            "fix",
        );
        state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
            version: 1,
            run_id: "run".into(),
            canonical_worktree: "root".into(),
            plan_scope: "plan".into(),
            host_session: None,
            host_window: None,
        });
        state.execution_binding = Some(pipeline::coordinator::ExecutionBinding {
            version: 1,
            binding_scope: "scope".into(),
            worktree_root: "root".into(),
            executable_path: "exe".into(),
            executable_sha256: "hash".into(),
        });
        let state_path = root.join(".dev/pipeline/plan/coordinator.json");
        fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
        let binding = serde_json::json!({"schema_version":1,"canonical_worktree":"root","canonical_prompt_path":"prompt","plan_scope":"plan","run_id":"run","task_id":task,"phase":"fix","commit":"commit","prompt_sha256":"prompt","execution_binding_sha256":"binding","baseline_sha256":"baseline","authority":{"kind":"fix","fix_authority_sha256":"authority"}});
        let key = super::super::dispatch::operation_key(&binding).unwrap();
        let runtime = format!(".dev/pipeline/plan/{task}/operations/{key}/attempt/claim.json");
        let claim = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":"attempt","original_lineage_id":"attempt","predecessor_attempt_id":null,"owner":{"pid":1,"process_birth":null},"driver_attempt":null,"coordinator_revision":null});
        let evidence = format!(".dev/pipeline/plan/{task}/recovery/attempt.json");
        fs::create_dir_all(root.join(&evidence).parent().unwrap()).unwrap();
        fs::create_dir_all(root.join(&runtime).parent().unwrap()).unwrap();
        let claim_bytes = serde_json::to_vec(&claim).unwrap();
        fs::write(root.join(&runtime), &claim_bytes).unwrap();
        let value = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":"attempt","expected_revision":0,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":runtime,"sha256":super::digest(&claim_bytes)}]});
        fs::write(root.join(&evidence), value.to_string()).unwrap();
        let read = |phase: &str| {
            super::read_recovery_investigation_in(
                &root,
                Path::new("plan.prompt.md"),
                &evidence,
                "attempt",
                phase,
                Some(task.as_str()),
            )
        };
        let request = read("implement").unwrap().request;
        assert_eq!(
            request.operation,
            pipeline::coordinator::RecoveryOperationKind::Fix
        );
        assert_eq!(request.phase, "fix");
        assert!(
            read("test").is_err(),
            "a fix coordinator phase is no test request"
        );
        assert!(read("audit").is_err());
        state.phase = "test".into();
        fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(
            read("implement").is_err(),
            "a test coordinator phase is no fix request"
        );
    }

    #[test]
    fn recovery_action_rejects_unknown_and_duplicate_fields() {
        let task = format!("{}-{:02}", 'T', 1);
        let action = serde_json::json!({
            "kind": "recover_operation",
            "binding": {
                "request": {
                    "expected_revision": 1, "operation": "regression", "plan_scope": "plan",
                    "run_id": "run", "task_id": task, "phase": "test",
                    "predecessor_attempt_id": "attempt", "operation_key": "key",
                    "prompt_sha256": "prompt", "execution_binding_sha256": "binding",
                    "commit": "commit", "recovery_evidence_sha256": "evidence"
                },
                "recovery_evidence": format!(".dev/pipeline/plan/{task}/recovery/attempt.json")
            }
        });
        let args = |value: String| vec!["pipeline".into(), "plan.prompt.md".into(), value];
        assert_eq!(
            super::parse(&args(action.to_string())).unwrap().action,
            super::ContinuationAction::RecoverOperation
        );
        let mut extra = action.clone();
        extra["binding"]["unexpected"] = true.into();
        assert!(super::parse(&args(extra.to_string())).is_err());
        let duplicate = action.to_string().replacen(
            "\"kind\":\"recover_operation\"",
            "\"kind\":\"recover_operation\",\"kind\":\"recover_operation\"",
            1,
        );
        assert!(super::parse(&args(duplicate)).is_err());
    }

    #[test]
    fn retained_operation_custody_stops_same_scope() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().join(".dev/pipeline/guide");
        std::fs::create_dir_all(root.join(".operation-custody")).unwrap();
        assert!(super::OperationCustody::acquire(repo.path(), "guide").is_err());
        assert!(root.join(".operation-custody").is_dir());
        assert!(super::OperationCustody::acquire(repo.path(), "other").is_ok());
    }

    fn fixture_task_id() -> String {
        format!("{}-{:02}", 'T', 1)
    }

    #[test]
    fn workdir_observation_publisher_reuses_frozen_sample() {
        use pipeline::{report::EvidenceStore, usage::Publication};

        let common = tempfile::tempdir().unwrap();
        let store = EvidenceStore::open(common.path()).unwrap();
        let capture = PhaseEvidenceCapture {
            run_id: "fixture-run".into(),
            task: fixture_task_id(),
            phase: "test".into(),
            attempt: "fixture-attempt".into(),
            prompt_sha256: "a".repeat(64),
            head_sha: "b".repeat(40),
            membership: None,
            snapshots: Default::default(),
            workdir_observation_store: Some(store.clone()),
        };
        let observed = WorktreeObservation {
            status: WorktreeObservationStatus::ObservedChange,
            sampled_before: "epoch+10s".into(),
            sampled_after: "epoch+11s".into(),
            before_paths_sha256: Some(digest(b"[]")),
            after_paths_sha256: Some(digest(br#"["changed.txt"]"#)),
            changed_paths: Some(vec!["changed.txt".into()]),
        };
        let sample = WorkdirObservationSample {
            terminal_state: Some(&TerminalState::WorkdirChanged),
            worktree: Some(&observed),
            recorded_at_unix_ms: 11_500,
        };
        let publish = |sample| capture.publish_workdir_observation(&store, sample);
        let read = || {
            store
                .read(&capture.run_id, "workdir-observation-fixture-attempt")
                .unwrap()
        };

        assert_eq!(publish(&sample).unwrap(), Publication::Published);
        let first = read();
        assert_eq!(first.recorded_at_unix_ms, sample.recorded_at_unix_ms);
        assert_eq!(first.content["sampled_before"], observed.sampled_before);
        assert_eq!(first.content["sampled_after"], observed.sampled_after);
        assert_eq!(publish(&sample).unwrap(), Publication::Replayed);
        assert_eq!(read(), first);

        let conflicting_sample = WorkdirObservationSample {
            terminal_state: Some(&TerminalState::NoReceipt),
            worktree: None,
            ..sample
        };
        let error = publish(&conflicting_sample).unwrap_err();
        assert!(
            error.contains("already exists with different content"),
            "{error}"
        );
        assert_eq!(read(), first);
    }

    #[test]
    fn design_stop_counts_only_consecutive_authorized_same_gate_repairs() {
        let fixture = tempfile::tempdir().unwrap();
        let task = fixture_task_id();
        let write_attempt = |id: &str| {
            fs::write(
                fixture.path().join(format!("{id}.log")),
                format!(
                    "attempt_id:       {id}\ntask_id: {task}\nphase: {}\nterminal_state: completed\n",
                    if id.starts_with("fix") {
                        "implement"
                    } else {
                        "audit"
                    }
                ),
            )
            .unwrap();
        };
        let record = |round: u8,
                      fix: &str,
                      attempt: &str,
                      gate: &str,
                      premise: &str,
                      outcome: &str,
                      resolution: &str,
                      origin: &str| {
            format!(
                "Pipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":{round},\"attempt_id\":\"{attempt}\",\"implement_fix_attempt_id\":\"{fix}\",\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"{gate}\",\"premise_id\":\"{premise}\",\"premise_text\":\"reproduce premise\",\"outcome\":\"{outcome}\",\"findings\":[{{\"finding_id\":\"stable-finding\",\"severity\":\"medium\",\"origin\":\"{origin}\",\"resolution\":\"{resolution}\",\"evidence\":[\"src/lib.rs:10\"]}}]}}]}}",
                "a".repeat(64),
                "b".repeat(40)
            )
        };
        let two_failures = format!(
            "{}\n{}",
            record(
                1,
                "fix-1",
                "audit-1",
                "gate-a",
                "premise-a",
                "fail",
                "open",
                "fix-regression"
            ),
            record(
                2,
                "fix-2",
                "audit-2",
                "gate-a",
                "premise-a",
                "fail",
                "open",
                "missing-contract"
            )
        );
        for id in ["fix-1", "audit-1", "fix-2", "audit-2"] {
            write_attempt(id);
        }
        assert!(repeated_repair_failure(&two_failures, &task, fixture.path()).is_some());

        let different_gate = format!(
            "{}\n{}",
            record(
                1,
                "fix-1",
                "audit-1",
                "gate-a",
                "premise-a",
                "fail",
                "open",
                "fix-regression"
            ),
            record(
                2,
                "fix-2",
                "audit-2",
                "gate-b",
                "premise-a",
                "fail",
                "open",
                "fix-regression"
            )
        );
        assert!(repeated_repair_failure(&different_gate, &task, fixture.path()).is_none());
        let interrupted_by_pass = format!(
            "{}\n{}",
            record(
                1,
                "fix-1",
                "audit-1",
                "gate-a",
                "premise-a",
                "fail",
                "open",
                "fix-regression"
            ),
            record(
                2,
                "fix-2",
                "audit-2",
                "gate-a",
                "premise-a",
                "pass",
                "fixed",
                "fix-regression"
            )
        );
        assert!(repeated_repair_failure(&interrupted_by_pass, &task, fixture.path()).is_none());
        let initial_round = format!(
            "{}\n{}",
            record(
                0,
                "",
                "audit-0",
                "gate-a",
                "premise-a",
                "fail",
                "open",
                "initial"
            ),
            record(
                1,
                "fix-1",
                "audit-1",
                "gate-a",
                "premise-a",
                "fail",
                "open",
                "fix-regression"
            )
        );
        assert!(repeated_repair_failure(&initial_round, &task, fixture.path()).is_none());
    }

    #[test]
    fn structured_security_gate_requires_explicit_completed_evidence() {
        let task = fixture_task_id();
        let evidence = |security_gate: &str, terminal: &str| {
            format!(
                "### [{task}]\nPipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"attempt-1\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"{terminal}\",\"security_gate\":\"{security_gate}\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"cli\",\"premise_id\":\"parse\",\"premise_text\":\"parse evidence\",\"outcome\":\"pass\",\"findings\":[]}}]}}",
                "a".repeat(64),
                "b".repeat(40)
            )
        };
        let safe = PipelineSafety {
            security_failed: false,
            requires_out_of_allowlist_fix: false,
            high_or_critical_finding_open: false,
        };
        let failed = PipelineSafety {
            security_failed: true,
            ..safe
        };
        assert_eq!(
            structured_security_gate(&evidence("fail", "completed"), "audit", &task),
            Ok(failed)
        );
        assert_eq!(
            structured_security_gate(&evidence("pass", "completed"), "audit", &task),
            Ok(safe)
        );
        assert_eq!(
            structured_security_gate(&evidence("pass", "started"), "audit", &task),
            Err(EvidenceRejection::Format)
        );
        assert_eq!(
            structured_security_gate("audit found a protected path", "audit", &task),
            Err(EvidenceRejection::Format)
        );
        assert_eq!(
            structured_security_gate(
                &format!(
                    "{}\n{}",
                    evidence("fail", "completed"),
                    evidence("pass", "completed")
                ),
                "audit",
                &task
            ),
            Err(EvidenceRejection::Format)
        );
    }

    use super::*;

    #[test]
    fn carried_entry_fresh_and_resume_classification() {
        let prompt = format!(".dev/plans/carried-entry-{}.prompt.md", std::process::id());
        let fresh = parse(&["pipeline".into(), prompt.clone()]).unwrap();
        assert!(is_fresh_entry(&fresh));
        let resume = parse(&[
            "pipeline".into(),
            prompt,
            "--resume".into(),
            "--task".into(),
            format!("T-{:02}", 1),
            "--phase".into(),
            "implement".into(),
        ])
        .unwrap();
        assert!(!is_fresh_entry(&resume));
    }

    fn linked_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let worktree = temp.path().join("linked");
        fs::create_dir_all(primary.join(".dev/plans")).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&primary, &["init", "-q", "-b", "main"]);
        git(
            &primary,
            &["config", "user.email", "fixture@example.invalid"],
        );
        git(&primary, &["config", "user.name", "Fixture"]);
        fs::write(primary.join(".dev/plans/entry.prompt.md"), "prompt\n").unwrap();
        git(&primary, &["add", "--all"]);
        git(&primary, &["commit", "-qm", "fixture"]);
        git(
            &primary,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "linked",
                worktree.to_str().unwrap(),
            ],
        );
        (
            temp,
            worktree.clone(),
            worktree.join(".dev/plans/entry.prompt.md"),
        )
    }

    #[test]
    fn recovery_refuses_retained_lock_and_projection_journal() {
        let (_temp, worktree, prompt) = linked_fixture();
        let primary = worktree.parent().unwrap().join("primary");
        let git = |cwd: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        fs::write(primary.join("primary-advance.txt"), "primary\n").unwrap();
        git(&primary, &["add", "--all"]);
        git(&primary, &["commit", "-qm", "fixture primary advance"]);
        let before_head = git(&worktree, &["rev-parse", "HEAD"]);
        let root = worktree.join(".dev/pipeline/entry");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(root.join(".coordinator-revision-lock")).unwrap();
        let error = recover_entry_worktree(&prompt, &worktree).unwrap_err();
        assert!(error.contains("retained coordinator lock"), "{error}");
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
        assert!(!worktree.join("primary-advance.txt").exists());
        fs::remove_dir(root.join(".coordinator-revision-lock")).unwrap();
        fs::write(root.join("projection-journal.json"), b"pending").unwrap();
        let error = recover_entry_worktree(&prompt, &worktree).unwrap_err();
        assert!(error.contains("projection journal"), "{error}");
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
        fs::remove_file(root.join("projection-journal.json")).unwrap();

        let mut state = CoordinatorState::new_legacy("entry", "prompt-hash", "task", "implement");
        state.active_attempt = Some(pipeline::coordinator::ActiveAttempt {
            attempt_id: "attempt".into(),
            task_id: "task".into(),
            phase: "implement".into(),
            process_id: None,
            process_birth: None,
            dispatch_claimed: false,
            route_binding: None,
        });
        fs::write(
            root.join("coordinator.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        assert!(!recover_entry_worktree(&prompt, &worktree).unwrap());
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
        assert!(!worktree.join("primary-advance.txt").exists());

        state.active_attempt = None;
        state.checkpoint = Some(pipeline::coordinator::SemanticCheckpoint {
            checkpoint_id: "checkpoint".into(),
            revision: 1,
            task_id: "task".into(),
            phase: "implement".into(),
            prompt_sha256: "prompt-hash".into(),
            execution_binding_sha256: "binding-hash".into(),
            commit: None,
            kind: pipeline::coordinator::CheckpointKind::TaskQuality,
            consumed_receipt_id: None,
        });
        fs::write(
            root.join("coordinator.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        assert!(!recover_entry_worktree(&prompt, &worktree).unwrap());
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), before_head);
        assert!(!worktree.join("primary-advance.txt").exists());
    }

    #[test]
    fn recovery_skips_non_git_and_primary_checkouts_without_creating_custody() {
        let temp = tempfile::tempdir().unwrap();
        let prompt = temp.path().join(".dev/plans/entry.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::write(&prompt, "prompt\n").unwrap();
        assert!(!recover_entry_worktree(&prompt, temp.path()).unwrap());
        assert!(!temp.path().join(".dev/pipeline").exists());

        let primary = temp.path().join("primary");
        fs::create_dir_all(&primary).unwrap();
        let output = std::process::Command::new("git")
            .current_dir(&primary)
            .args(["init", "-q", "-b", "main"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!recover_entry_worktree(&prompt, &primary).unwrap());
        assert!(!primary.join(".dev/pipeline").exists());
    }

    #[test]
    fn recovery_owner_liveness_only_refuses_positive_identity() {
        assert!(recovery_owner_observed_alive(Some("birth"), Some("birth")));
        assert!(!recovery_owner_observed_alive(Some("birth"), None));
        assert!(!recovery_owner_observed_alive(None, None));
        assert!(!recovery_owner_observed_alive(Some("birth"), Some("other")));
    }

    #[test]
    fn recovery_classifier_accepts_only_guarded_entry() {
        let prompt = format!(".dev/plans/recovery-entry-{}.prompt.md", std::process::id());
        let entry = vec!["pipeline".into(), prompt.clone()];
        assert_eq!(fresh_entry_prompt(&entry), Some(PathBuf::from(&prompt)));
        let task = format!("T-{:02}", 1);
        let resume = vec![
            "pipeline".into(),
            prompt.clone(),
            "--resume".into(),
            "--task".into(),
            task,
            "--phase".into(),
            "implement".into(),
        ];
        assert!(fresh_entry_prompt(&resume).is_none());
        let phase = vec![
            "pipeline".into(),
            prompt.clone(),
            "--phase".into(),
            "implement".into(),
        ];
        assert!(fresh_entry_prompt(&phase).is_none());
        for action in [
            "--status",
            "--submit-checkpoint-receipt",
            "--close",
            "--abandon",
        ] {
            assert!(
                fresh_entry_prompt(&["pipeline".into(), prompt.clone(), action.into()]).is_none()
            );
        }
        let raw_spec = vec!["pipeline".into(), "task-spec.json".into()];
        assert!(fresh_entry_prompt(&raw_spec).is_none());
    }

    #[test]
    fn recovery_rejects_target_escape_before_creating_custody_state() {
        let (_temp, worktree, _) = linked_fixture();
        let outside = worktree.parent().unwrap().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let target_prompt = outside.join("entry.prompt.md");
        fs::write(&target_prompt, "outside prompt\n").unwrap();
        let error = recover_entry_worktree(&target_prompt, &worktree).unwrap_err();
        assert!(error.contains("outside the linked worktree"), "{error}");
        assert!(!worktree.join(".dev/pipeline").exists());
    }

    #[cfg(windows)]
    #[test]
    fn recovery_rejects_junction_escape_before_creating_custody_state() {
        let (_temp, worktree, _) = linked_fixture();
        let outside = worktree.parent().unwrap().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let junction = worktree.join("redirected");
        let status = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success(), "could not create fixture junction");

        let error =
            recover_entry_worktree(&junction.join("entry.prompt.md"), &worktree).unwrap_err();
        assert!(error.contains("parent resolves outside"), "{error}");
        assert!(!worktree.join(".dev/pipeline").exists());
    }
    use pipeline::task_spec::{extract_open_retry_handoff, RetryHandoffError};
    use tempfile::TempDir;

    const DATE: &str = "2026-10-18";
    fn fixture_prompt() -> String {
        format!(
            "# Plan Prompt: Demo\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {t}\n\n## Test Results\n\n### [{t}]\n\nVerdict: FAIL\n\n## Review Results\n",
            t = tid(1)
        )
    }

    #[test]
    fn canonical_execution_criterion_artifact_set_refuses_missing_or_empty_files() {
        let task = format!("T-{:02}", 1);
        let prompt = |files: &str| {
            format!("## Tasks\n\n- [ ] {task} — Touches `src/narrative.rs`.\n{files}")
        };
        assert_eq!(
            super::criterion_artifact_paths(
                &prompt("  - **Files**: `src/declared.rs`\n"),
                std::iter::once(task.as_str()),
            ),
            Ok(std::collections::BTreeSet::from([
                "src/declared.rs".to_string()
            ]))
        );
        for files in ["", "  - **Files**:\n"] {
            let error =
                super::criterion_artifact_paths(&prompt(files), std::iter::once(task.as_str()))
                    .unwrap_err();
            assert!(
                error.contains(&format!("invalid Files field for {task}")),
                "{files:?}: {error}"
            );
        }
    }

    #[test]
    fn canonical_execution_observation_records_files_or_the_parser_error() {
        let task = format!("T-{:02}", 1);
        let prompt = |files: &str| {
            format!("## Tasks\n\n- [ ] {task} — Touches `src/narrative.rs`.\n{files}")
        };
        let valid = super::observation_request(
            "Resume",
            Some(&task),
            "test",
            &prompt("  - **Files**: `src/declared.rs`\n"),
        );
        assert_eq!(
            valid["allowed_files"],
            serde_json::json!(["src/declared.rs"])
        );
        assert!(valid.get("allowed_files_error").is_none(), "{valid}");
        for files in ["", "  - **Files**:\n"] {
            let refused = super::observation_request("Resume", Some(&task), "test", &prompt(files));
            assert_eq!(refused["allowed_files"], serde_json::json!([]));
            assert_eq!(
                refused["allowed_files_error"],
                serde_json::json!(pipeline::task_spec::parse_plan_task_files(
                    &prompt(files),
                    &task
                )
                .unwrap_err()
                .to_string())
            );
        }
    }

    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    fn count(text: &str, needle: &str) -> usize {
        text.matches(needle).count()
    }

    #[test]
    fn resume_phase_handler_maps_only_phases_resume_handles() {
        assert_eq!(
            resume_phase_handler("implement"),
            Some(ResumePhaseHandler::Implement)
        );
        assert_eq!(resume_phase_handler("fix"), Some(ResumePhaseHandler::Fix));
        assert_eq!(
            resume_phase_handler("test"),
            Some(ResumePhaseHandler::TestOrAudit)
        );
        assert_eq!(
            resume_phase_handler("audit"),
            Some(ResumePhaseHandler::TestOrAudit)
        );
        assert_eq!(
            resume_phase_handler("converge"),
            Some(ResumePhaseHandler::Converge)
        );
        for phase in [
            "",
            "Test",
            "fix ",
            "review",
            "goal-backward",
            "boundary-widening",
        ] {
            assert_eq!(
                resume_phase_handler(phase),
                None,
                "{phase:?} must fail closed"
            );
        }
    }

    fn semicolon_outside_code_span(line: &str) -> bool {
        let mut in_code = false;
        line.chars().any(|ch| match ch {
            '`' => {
                in_code = !in_code;
                false
            }
            ';' | '\u{FF1B}' => !in_code,
            _ => false,
        })
    }

    fn handoff_block_lines<'a>(text: &'a str, task: &str, origin: &str) -> Vec<&'a str> {
        let heading = retry_handoff_heading(task, origin);
        let lines: Vec<&str> = text.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.trim() == heading)
            .expect("retry handoff heading written");
        let end = lines[start + 1..]
            .iter()
            .position(|line| line.trim_start().starts_with("#### ") || line.starts_with("## "))
            .map_or(lines.len(), |offset| start + 1 + offset);
        lines[start..end].to_vec()
    }

    #[test]
    fn prompt_prose_semicolon_cleaner_replaces_only_outside_code_spans() {
        assert_eq!(
            clean_prompt_prose("a; b `c;d` e\u{FF1B} f"),
            "a. b `c;d` e. f"
        );
        assert_eq!(clean_prompt_prose("no marks"), "no marks");
    }

    #[test]
    fn prompt_prose_semicolon_open_and_append_write_no_prose_semicolon() {
        let task = format!("T-{:02}", 1);
        let first = write_retry_handoff(
            &fixture_prompt(),
            &task,
            "TEST",
            "lint; fmt `x;y`",
            DATE,
            "abc123",
        );
        let second = write_retry_handoff(
            &first,
            &task,
            "TEST",
            "second; attempt\u{FF1B} done",
            DATE,
            "def456",
        );

        let block = handoff_block_lines(&second, &task, "TEST");
        for line in &block {
            assert!(!semicolon_outside_code_span(line), "{line}");
        }
        assert!(block.iter().any(|line| line.contains(&format!(
            "  1. {DATE} — TEST verdict failed (lint. fmt `x;y`)."
        ))));
        assert!(block.iter().any(|line| line.contains(&format!(
            "  2. {DATE} — TEST verdict failed (second. attempt. done)."
        ))));
        assert!(block
            .iter()
            .any(|line| line.contains("     - Commit: def456")));

        let open = extract_open_retry_handoff(&second, &task).expect("one OPEN handoff");
        assert_eq!(open.origin_phase, "TEST");
        assert!(open
            .problem
            .contains("TEST verdict failed (second. attempt. done)."));
        assert_eq!(
            count(&second, &format!("#### Retry Handoff — {task} / TEST")),
            1
        );
    }

    #[test]
    fn prompt_prose_semicolon_resolve_writes_no_prose_semicolon() {
        let task = format!("T-{:02}", 1);
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &task,
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let resolved = resolve_retry_handoff(&opened, &task, "TEST", "pass; confirmed `a;b`");

        let block = handoff_block_lines(&resolved, &task, "TEST");
        for line in &block {
            assert!(!semicolon_outside_code_span(line), "{line}");
        }
        assert!(block.iter().any(|line| line.trim() == "- Status: RESOLVED"));
        assert!(block
            .iter()
            .any(|line| line.contains("- Next human step: pass. confirmed `a;b`")));
        assert!(extract_open_retry_handoff(&resolved, &task).is_err());
    }

    #[test]
    fn handoff_opens_status_notes_when_missing_and_points_at_test_results() {
        let text = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );

        let open = extract_open_retry_handoff(&text, &tid(1)).expect("one OPEN handoff");
        assert_eq!(open.origin_phase, "TEST");
        assert!(open
            .problem
            .contains("TEST verdict failed (test-verdict-failed)"));
        assert!(open
            .next_human_step
            .contains(&format!("`## Test Results` > `### [{}]`", tid(1))));
        assert!(open.next_human_step.contains("allowlist"));
        assert!(text.contains(&format!(
            "  - Test Results: `## Test Results` > `### [{}]`",
            tid(1)
        )));
        assert!(text.contains("  - Review Results: not-applicable"));
        assert!(text.contains("     - Commit: abc123"));
        assert_eq!(count(&text, "### Handoff Notes"), 1);
        let notes = text.find("### Handoff Notes").unwrap();
        let results = text.find("## Test Results").unwrap();
        assert!(notes < results, "handoff must sit under ## Status");
    }

    #[test]
    fn handoff_opens_under_existing_notes_and_drops_none_placeholder() {
        let prompt = &format!(
            "## Status\n\nWorkflow: IMPLEMENT\n\n### Handoff Notes\n\nNone.\n\n## Review Results\n\n### [{}]\n\nVerdict: REJECT\n",
            tid(1)
        );
        let text = write_retry_handoff(
            prompt,
            &tid(1),
            "AUDIT",
            "audit-verdict-failed",
            DATE,
            "def456",
        );

        assert!(!text.lines().any(|line| line.trim() == "None."));
        let open = extract_open_retry_handoff(&text, &tid(1)).expect("one OPEN handoff");
        assert_eq!(open.origin_phase, "AUDIT");
        assert!(open
            .next_human_step
            .contains(&format!("`## Review Results` > `### [{}]`", tid(1))));
        assert!(text.contains("  - Test Results: not-applicable"));
        assert!(text.contains(&format!(
            "  - Review Results: `## Review Results` > `### [{}]`",
            tid(1)
        )));
    }

    #[test]
    fn repeated_failure_of_same_origin_appends_attempt_without_new_block() {
        let first = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let second = write_retry_handoff(
            &first,
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "def456",
        );

        assert_eq!(
            count(&second, &format!("#### Retry Handoff — {} / TEST", tid(1))),
            1
        );
        assert!(second.contains("  1. 2026-10-18 — TEST verdict failed (test-verdict-failed)."));
        assert!(second.contains("  2. 2026-10-18 — TEST verdict failed (test-verdict-failed)."));
        assert!(second.contains("     - Commit: def456"));
        let open = extract_open_retry_handoff(&second, &tid(1)).expect("still one OPEN handoff");
        assert_eq!(open.origin_phase, "TEST");
        let next = second.find("- Next human step:").unwrap();
        let attempt_two = second.find("  2. 2026-10-18").unwrap();
        assert!(attempt_two < next, "attempt must precede Next human step");
    }

    #[test]
    fn passing_verdict_resolves_open_block_and_extraction_reports_not_found() {
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let resolved = resolve_retry_handoff(
            &opened,
            &tid(1),
            "TEST",
            "Cleared by a passing TEST verdict.",
        );

        assert_eq!(
            extract_open_retry_handoff(&resolved, &tid(1)),
            Err(RetryHandoffError::NotFound { task_id: tid(1) })
        );
        assert_eq!(count(&resolved, "- Status: RESOLVED"), 1);
        assert!(resolved.contains("- Next human step: Cleared by a passing TEST verdict."));
        assert_eq!(
            count(
                &resolved,
                &format!("#### Retry Handoff — {} / TEST", tid(1))
            ),
            1,
            "history is kept"
        );
    }

    #[test]
    fn resolve_leaves_other_origin_and_missing_block_unchanged() {
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        assert_eq!(
            resolve_retry_handoff(&opened, &tid(1), "AUDIT", "Cleared."),
            opened,
            "AUDIT resolve must not touch the TEST block"
        );
        assert_eq!(
            resolve_retry_handoff(&fixture_prompt(), &tid(1), "TEST", "Cleared."),
            fixture_prompt(),
            "resolve without a block is a no-op"
        );
    }

    #[test]
    fn failure_after_resolved_block_opens_a_fresh_open_block() {
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let resolved = resolve_retry_handoff(&opened, &tid(1), "TEST", "Cleared.");
        let reopened = write_retry_handoff(
            &resolved,
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "fed789",
        );

        assert_eq!(
            count(
                &reopened,
                &format!("#### Retry Handoff — {} / TEST", tid(1))
            ),
            2
        );
        assert_eq!(count(&reopened, "- Status: OPEN"), 1);
        assert_eq!(count(&reopened, "- Status: RESOLVED"), 1);
        assert!(extract_open_retry_handoff(&reopened, &tid(1)).is_ok());
    }

    #[test]
    fn crlf_prompt_keeps_crlf_line_endings() {
        let prompt = fixture_prompt().replace('\n', "\r\n");
        let text = write_retry_handoff(
            &prompt,
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );

        assert!(extract_open_retry_handoff(&text, &tid(1)).is_ok());
        assert!(
            !text.replace("\r\n", "").contains('\n'),
            "no bare LF may remain"
        );
    }

    #[test]
    fn bounded_results_fill_real_records_guarded_placement() {
        let fixture = super::super::dispatch::bounded_fill_fixture::build();
        let mut manifest = guarded_placement_manifest(&fixture.root);
        manifest.prompt = fixture.source.clone();
        manifest.task = fixture.task.clone();
        std::fs::write(&manifest.spec_path, &fixture.spec).unwrap();
        manifest.spec_sha256 = format!("{:x}", sha2::Sha256::digest(fixture.spec.as_bytes()));
        let receipt_path = manifest.receipt_path.as_ref().unwrap();
        std::fs::write(receipt_path, &fixture.receipt).unwrap();
        let filled = super::super::dispatch::validate_bounded_host_receipt(
            &manifest,
            fixture.prompt.as_bytes(),
            fixture.receipt.as_bytes(),
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&filled)
            .contains(&serde_json::to_string(&fixture.result).unwrap()));
        let mut repair = None;
        let placement_kind = std::cell::Cell::new(None);
        let mut placement = guarded_host_placement(
            &manifest,
            fixture.prompt.as_bytes(),
            &mut repair,
            &placement_kind,
        );
        placement(fixture.receipt.as_bytes()).unwrap();
        let written = std::fs::read_to_string(&fixture.source).unwrap();
        assert!(written.contains(&serde_json::to_string(&fixture.result).unwrap()));
        assert_eq!(
            std::fs::read(receipt_path).unwrap(),
            fixture.receipt.as_bytes()
        );
        let _ = &fixture.temp;
    }

    fn guarded_placement_manifest(root: &Path) -> dispatch::host_attempt_state::HostAttemptState {
        dispatch::host_attempt_state::HostAttemptState {
            attempt_id: "host_test".into(),
            worktree: root.to_path_buf(),
            prompt: root.join("prompt.md"),
            task: tid(1),
            phase: "test".into(),
            profile: "codex_stop_v1".into(),
            run_id: "run-1".into(),
            host: "codex".into(),
            mode: "host-subagent".into(),
            spec_path: root.join("attempt.spec.md"),
            spec_sha256: "0".repeat(64),
            receipt_path: Some(root.join("receipt.md")),
            log_path: root.join("attempt.log.md"),
            snapshot_path: root.join("snapshot.bak"),
            started_at: "2026-10-23T00:00:00.000Z".into(),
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
            prompt_sha256: None,
            receipt_sha256: None,
            log_sha256: None,
            snapshot_sha256: None,
            worktree_status_sha256: None,
            worktree_diff_sha256: None,
            receipt_format: Some(crate::commands::dispatch::AUDIT_RECEIPT_FORMAT),
        }
    }

    #[test]
    fn guarded_placement_render_validation_is_rejected_before_write() {
        let root = TempDir::new().unwrap();
        let manifest = guarded_placement_manifest(root.path());
        let mut repair = None;
        let placement_kind = std::cell::Cell::new(None);
        let mut placement = guarded_host_placement(
            &manifest,
            b"not a task prompt",
            &mut repair,
            &placement_kind,
        );
        let error = placement(b"invalid receipt").unwrap_err();

        assert_eq!(
            error.outcome,
            dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
        );
        assert!(!manifest.prompt.exists());
    }

    #[test]
    fn guarded_placement_prompt_write_failure_is_may_have_written() {
        let root = TempDir::new().unwrap();
        let manifest = guarded_placement_manifest(root.path());
        std::fs::create_dir_all(&manifest.prompt).unwrap();
        let snapshot = b"# Plan\n\n## Test Results\n\n## Review Results\n";
        let receipt = format!(
            "### [{}] 2026-10-23\n\n**Verdict:** PASS\n**Evidence:** test evidence\n",
            tid(1)
        );
        let mut repair = None;
        let placement_kind = std::cell::Cell::new(None);
        let mut placement =
            guarded_host_placement(&manifest, snapshot, &mut repair, &placement_kind);
        let error = placement(receipt.as_bytes()).unwrap_err();

        assert_eq!(
            error.outcome,
            dispatch::run::HostAttemptPlacementOutcome::MayHaveWritten
        );
        assert!(!error.cause.is_empty());
        assert!(manifest.prompt.is_dir());
    }

    #[test]
    fn guarded_host_close_places_derived_payload_from_the_sealed_snapshot() {
        let root = TempDir::new().unwrap();
        let task = tid(11);
        let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — guarded close probe\n\n## Test Results\n\n## Review Results\n"
        );
        let mut manifest = guarded_placement_manifest(root.path());
        manifest.task = task.clone();
        manifest.phase = "test".into();
        manifest.snapshot_sha256 = Some(digest(snapshot.as_bytes()));
        let original = format!(
            "\u{feff}### [{task}] 2026-10-27\n\nCommand: guarded tester\nResult: PASS\n**Verdict:** PASS\n"
        );
        let original_digest = digest(original.as_bytes());
        let mut repair = Some(super::super::format_repair::RepairInvocation {
            invocation_id: "guarded-probe".into(),
            next_round: 1,
        });
        let placement_kind = std::cell::Cell::new(None);
        let mut placement =
            guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &placement_kind);
        let result = placement(original.as_bytes());
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(digest(original.as_bytes()), original_digest);
        let written = std::fs::read(&manifest.prompt).unwrap();
        assert!(String::from_utf8_lossy(&written).contains("Evidence:"));
        drop(placement);

        let placement_kind = std::cell::Cell::new(None);
        let mut missing_evidence =
            guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &placement_kind);
        let error =
            missing_evidence(b"Command: guarded tester\nEvidence: result missing\n").unwrap_err();
        assert_eq!(
            error.outcome,
            dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
        );

        drop(missing_evidence);
        let bounded = snapshot.replace("## Test Results","  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n\n## Test Results");
        let placement_kind = std::cell::Cell::new(None);
        let mut bounded_placement =
            guarded_host_placement(&manifest, bounded.as_bytes(), &mut repair, &placement_kind);
        let error = bounded_placement(original.as_bytes()).unwrap_err();
        assert_eq!(
            error.outcome,
            dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
        );
        assert_eq!(
            std::fs::read(&manifest.prompt).unwrap(),
            written,
            "missing bounded proof must not alter the prompt"
        );
    }

    /// A coordinator path and a prompt with one AUDIT result for the shared judgment.
    fn host_verdict_fixture(receipt: &str) -> (TempDir, PathBuf, PathBuf, String) {
        let root = TempDir::new().unwrap();
        let task = fixture_task_id();
        let scope = root.path().join(".dev/pipeline/verdict");
        fs::create_dir_all(&scope).unwrap();
        let prompt = root.path().join(".dev/plans/verdict.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::write(
            &prompt,
            format!(
                "# Verdict\n\n## Tasks\n\n- [ ] {task} — Work.\n\n## Review Results\n\n{receipt}\n"
            ),
        )
        .unwrap();
        (root, scope.join("coordinator.json"), prompt, task)
    }

    fn host_verdict_audit_receipt(task: &str, marker: &str) -> String {
        format!(
            "### [{task}] 2026-11-28\n<!-- AUDIT_REVIEW: {marker} -->\nPipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"attempt-1\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"AUDITOR\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"cli\",\"premise_id\":\"parse\",\"premise_text\":\"parse evidence\",\"outcome\":\"pass\",\"findings\":[]}}]}}",
            "a".repeat(64),
            "b".repeat(40)
        )
    }

    fn host_verdict_state(task: &str) -> CoordinatorState {
        let mut state = CoordinatorState::new_legacy("verdict", "hash", task.to_string(), "audit");
        state.claim_attempt("attempt-1".into()).unwrap();
        state
    }

    fn host_verdict_judge(
        state: &mut CoordinatorState,
        path: &Path,
        prompt: &Path,
        task: &str,
        mode: AttemptCloseMode,
    ) -> PhaseVerdict {
        evaluate_phase_result(
            state,
            &PhaseResultInput {
                path,
                prompt,
                task,
                phase: "audit",
                dispatched: ExitCode::Success,
                missing_host_checkpoint: false,
                route_digest: None,
                mode,
                attempt_id: "attempt-1",
                dispatch_failure: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn host_verdict_shared_function_matches_routed_result() {
        for marker in ["CLEAR", "FINDINGS-OPEN"] {
            let task = fixture_task_id();
            let (_root, path, prompt, task) =
                host_verdict_fixture(&host_verdict_audit_receipt(&task, marker));
            let mut routed = host_verdict_state(&task);
            let mut host = host_verdict_state(&task);
            // A consumed host checkpoint has already ended the attempt.
            host.active_attempt = None;
            let routed_verdict =
                host_verdict_judge(&mut routed, &path, &prompt, &task, AttemptCloseMode::Routed);
            let host_verdict = host_verdict_judge(
                &mut host,
                &path,
                &prompt,
                &task,
                AttemptCloseMode::HostConsumed,
            );
            assert_eq!(routed_verdict, host_verdict, "{marker}");
            assert_eq!(
                routed_verdict == PhaseVerdict::Pass,
                marker == "CLEAR",
                "{marker}"
            );
            assert_eq!(routed.last_verified_evidence, host.last_verified_evidence);
            assert_eq!(routed.next_action, host.next_action);
            assert!(routed.active_attempt.is_none());
        }
    }

    #[test]
    fn host_verdict_consume_and_judgment_are_one_write() {
        let task = fixture_task_id();
        let (_root, path, prompt, task) =
            host_verdict_fixture(&host_verdict_audit_receipt(&task, "CLEAR"));
        let mut state = host_verdict_state(&task);
        let mut writes = Vec::new();
        let verdict = host_consume_then_judge(
            &mut state,
            |state| {
                state.active_attempt = None;
                state.next_action = NextAction::ResumeTask {
                    task_id: state.task_id.clone(),
                    phase: "audit".into(),
                };
                Ok(())
            },
            |state| {
                let verdict = host_verdict_judge(
                    state,
                    &path,
                    &prompt,
                    &task,
                    AttemptCloseMode::HostConsumed,
                );
                host_judgment_follow_up(state, &task, "audit", verdict, true);
                Ok(Some(verdict))
            },
            |state| {
                writes.push(state.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(verdict, Some(PhaseVerdict::Pass));
        assert_eq!(writes.len(), 1);
        assert!(!matches!(
            &writes[0].next_action,
            NextAction::ResumeTask { phase, .. } if phase == "audit"
        ));
        assert_eq!(
            writes[0].last_verified_evidence.as_deref(),
            Some("audit-verdict:pass")
        );

        let mut state = host_verdict_state(&task);
        let mut calls = 0;
        let refused = host_consume_then_judge(
            &mut state,
            |_| Ok(()),
            |_| Ok(None),
            |_| {
                calls += 1;
                Err("disk full".to_string())
            },
        );
        assert!(refused.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn host_verdict_overwrites_same_phase_resume() {
        for (marker, phase) in [("CLEAR", "audit"), ("FINDINGS-OPEN", "audit")] {
            let task = fixture_task_id();
            let (_root, path, prompt, task) =
                host_verdict_fixture(&host_verdict_audit_receipt(&task, marker));
            let mut state = host_verdict_state(&task);
            state.active_attempt = None;
            state.next_action = NextAction::ResumeTask {
                task_id: task.clone(),
                phase: phase.into(),
            };
            let verdict = host_verdict_judge(
                &mut state,
                &path,
                &prompt,
                &task,
                AttemptCloseMode::HostConsumed,
            );
            host_judgment_follow_up(&mut state, &task, phase, verdict, true);
            assert!(
                !matches!(&state.next_action, NextAction::ResumeTask { phase: p, .. } if p == phase),
                "{marker}: {:?}",
                state.next_action
            );
        }
        assert_eq!(
            next_action_after_pass(&fixture_task_id(), "test", true),
            Some(NextAction::ResumeTask {
                task_id: fixture_task_id(),
                phase: "audit".into()
            })
        );
    }

    #[test]
    fn unified_audit_dispatch_passing_test_converges_when_audit_is_not_required() {
        let task = fixture_task_id();
        assert_eq!(guarded_phase_list("test", false), ["test"]);
        assert_eq!(guarded_phase_list("test", true), ["test", "audit"]);
        assert_eq!(guarded_phase_list("audit", true), ["audit"]);
        assert_eq!(
            next_action_after_pass(&task, "test", false),
            Some(NextAction::StartTask {
                task_id: task.clone(),
                phase: "converge".into()
            })
        );

        let mut state = host_verdict_state(&task);
        state.phase = "test".into();
        state.active_attempt = None;
        host_judgment_follow_up(&mut state, &task, "test", PhaseVerdict::Pass, false);
        assert_eq!(state.phase, "converge");
        assert_eq!(
            state.next_action,
            NextAction::StartTask {
                task_id: task,
                phase: "converge".into()
            }
        );
    }

    #[test]
    fn stop_vocabulary_usage_reason_uses_the_shared_mapping() {
        let blocked = |reason: &str| NextAction::Blocked {
            reason: reason.into(),
        };
        for (reason, expected) in [
            ("format-repair:test", None),
            ("format-repair-exhausted:test", Some("gal-defect")),
            ("executor-failure:audit", Some("gal-defect")),
            ("design-defect:gate", Some("design-defect")),
            ("retry-limit-exhausted", Some("retry-ceiling")),
            ("prompt-size-exceeded", Some("prompt-size-exceeded")),
            ("something-else", None),
        ] {
            assert_eq!(
                usage_stop_reason(Some(&blocked(reason))),
                expected,
                "{reason}"
            );
        }
        assert_eq!(
            usage_stop_reason(Some(&NextAction::AwaitOrchestrator {
                checkpoint_id: "checkpoint".into()
            })),
            None
        );
        assert_eq!(usage_stop_reason(Some(&NextAction::Complete)), None);
        assert_eq!(usage_stop_reason(None), None);
    }

    #[test]
    fn pipeline_terminal_decisions() {
        for action in [
            NextAction::AwaitOrchestrator {
                checkpoint_id: "checkpoint".into(),
            },
            NextAction::RetryTask {
                task_id: fixture_task_id(),
                phase: "test".into(),
                attempt: 2,
            },
            NextAction::ResumeTask {
                task_id: fixture_task_id(),
                phase: "audit".into(),
            },
            NextAction::StartTask {
                task_id: fixture_task_id(),
                phase: "test".into(),
            },
        ] {
            assert_eq!(usage_stop_reason(Some(&action)), None, "{action:?}");
        }
        for reason in [
            "security-or-protected-path-finding",
            "boundary-violation",
            "boundary-widening-recheck-failed",
        ] {
            let expected = if reason.starts_with("security") {
                "security-protected-path"
            } else {
                "boundary-scope-decision"
            };
            assert_eq!(
                classify_blocked_reason(reason),
                BlockedReason::Stops(expected),
                "{reason}"
            );
        }
    }

    #[test]
    fn blocked_reason_classification_is_exhaustive() {
        let literals = [
            "attempt-owner-unknown",
            "boundary-violation",
            "boundary-widening-recheck-failed",
            "design-defect:blocked",
            "entry-latch-pending",
            "executor-failure:fix",
            "format-repair-exhausted:test",
            "format-repair:test",
            "host-checkpoint-pending",
            "host-close:completed",
            "retry-limit-exhausted",
            "security-or-protected-path-finding",
        ];
        for reason in literals {
            let class = classify_blocked_reason(reason);
            assert_ne!(class, BlockedReason::Unlisted, "{reason}");
            if let BlockedReason::Stops(stop) = class {
                assert!(super::super::usage::is_stop_reason(stop), "{reason}");
            }
        }
        // Every literal written at a Blocked construction site must be listed above.
        for source in [
            include_str!("pipeline_driver.rs"),
            include_str!("../../../pipeline/src/coordinator.rs"),
        ] {
            // A working tree with CRLF line endings must split at the same place as a LF one.
            let source = source.replace("\r\n", "\n");
            let product = source.split("#[cfg(test)]\nmod tests").next().unwrap();
            for site in product.split("NextAction::Blocked {").skip(1) {
                let body = site.split('}').next().unwrap_or_default();
                if let Some(literal) = body
                    .split_once("reason: \"")
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .map(|(literal, _)| literal)
                    .filter(|literal| !literal.contains('{'))
                {
                    assert!(literals.contains(&literal), "{literal}");
                }
            }
        }
        assert_eq!(
            classify_blocked_reason("something-else"),
            BlockedReason::Unlisted
        );
    }
    #[test]
    fn failure_kind_verdict_precedes_evidence() {
        use pipeline::failure_triage::FailureKind;
        let task = fixture_task_id();
        let broken = "Pipeline Evidence: {not json";
        for (result, phase, expected) in [
            (
                format!("Verdict: FAIL\n{broken}"),
                "test",
                FailureKind::Semantic,
            ),
            (
                format!("Verdict: blocked\n{broken}"),
                "test",
                FailureKind::Semantic,
            ),
            (
                format!("Verdict: PASS\n{broken}"),
                "test",
                FailureKind::Format,
            ),
            (broken.to_string(), "test", FailureKind::Format),
            (
                format!("Verdict: MAYBE\n{broken}"),
                "test",
                FailureKind::Format,
            ),
            (
                format!("<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\n{broken}"),
                "audit",
                FailureKind::Semantic,
            ),
            (
                format!("<!-- AUDIT_REVIEW: CLEAR -->\n{broken}"),
                "audit",
                FailureKind::Format,
            ),
            // A well-formed result that the judgment still fails is semantic.
            (
                host_verdict_audit_receipt(&task, "CLEAR"),
                "audit",
                FailureKind::Semantic,
            ),
        ] {
            assert_eq!(
                result_failure_kind(&result, phase, &task),
                Some(expected),
                "{result}"
            );
        }
    }

    #[test]
    fn failure_kind_evidence_check_order() {
        let task = fixture_task_id();
        let valid = host_verdict_audit_receipt(&task, "CLEAR");
        let completed = "\"executor_terminal_state\":\"completed\"";
        let state = |value: &str| {
            valid.replace(
                completed,
                &format!("\"executor_terminal_state\":\"{value}\""),
            )
        };
        let bad_producer =
            |text: String| text.replace("\"producer\":\"AUDITOR\"", "\"producer\":\"NOBODY\"");
        let gate = |text: &str| structured_security_gate(text, "audit", &task);
        assert!(gate(&valid).is_ok());
        // The key set is checked before `executor_terminal_state`.
        let missing_key = state("timeout").replace(",\"requires_out_of_allowlist_fix\":false", "");
        assert_eq!(gate(&missing_key), Err(EvidenceRejection::Format));
        // `executor_terminal_state` is checked before every other field.
        for value in crate::commands::dispatch::REDISPATCHABLE_TERMINAL_STATES {
            assert_eq!(
                gate(&bad_producer(state(value))),
                Err(EvidenceRejection::Executor),
                "{value}"
            );
        }
        for value in ["workdir-escape", "workdir-changed"] {
            assert_eq!(
                gate(&bad_producer(state(value))),
                Err(EvidenceRejection::Unclassified),
                "{value}"
            );
        }
        assert_eq!(gate(&state("exploded")), Err(EvidenceRejection::Format));
        assert_eq!(
            gate(&bad_producer(valid.clone())),
            Err(EvidenceRejection::Format)
        );
        assert_eq!(gate("no evidence line"), Err(EvidenceRejection::Format));
        assert_eq!(
            gate(&format!("{valid}\n{valid}")),
            Err(EvidenceRejection::Format)
        );
        assert_eq!(
            gate("Pipeline Evidence: [1, 2]"),
            Err(EvidenceRejection::Format)
        );
    }

    #[test]
    fn failure_kind_host_close_errors_map_to_kinds() {
        use super::super::dispatch::{
            rejected_host_placement, uncertain_host_placement, PhaseFailure,
        };
        use dispatch::run::HostAttemptCloseError as Close;
        let rejected = Close::Placement(rejected_host_placement("bad receipt"));
        let uncertain = Close::Placement(uncertain_host_placement("prompt write failed"));
        assert_eq!(
            host_close_failure(&rejected, "test"),
            HostCloseFailure::Kind(PhaseFailure::Format)
        );
        assert_eq!(
            host_close_failure(&uncertain, "test"),
            HostCloseFailure::Kind(PhaseFailure::Unclassified)
        );
        assert_eq!(
            host_close_failure(&Close::NoWriteback, "fix"),
            HostCloseFailure::Kind(PhaseFailure::Executor)
        );
        assert_eq!(
            host_close_failure(&Close::NoWriteback, "implement"),
            HostCloseFailure::Kind(PhaseFailure::Unclassified)
        );
        for phase in ["test", "audit", "fix"] {
            assert_eq!(
                host_close_failure(&Close::WorkdirChanged, phase),
                HostCloseFailure::BoundaryRoute
            );
        }
        for error in [
            Close::Session,
            Close::ModelEvidenceMissing,
            Close::ModelTierMismatch,
            Close::Lease,
            Close::Identity,
            Close::Claim,
            Close::Mutex,
            Close::Log,
            Close::Receipt,
            Close::Prompt,
            Close::Cleanup,
            Close::PlacedNotPublished,
            Close::Manifest,
            Close::Publish,
        ] {
            for phase in ["test", "audit", "fix", "implement"] {
                assert_eq!(
                    host_close_failure(&error, phase),
                    HostCloseFailure::Kind(PhaseFailure::Unclassified),
                    "{error:?} {phase}"
                );
            }
        }
        // A rejected placement takes the kind of the rejecting step.
        assert_eq!(
            host_resume_failure(&rejected, "test", Some(PhaseFailure::Executor)),
            HostCloseFailure::Kind(PhaseFailure::Executor)
        );
        assert_eq!(
            host_resume_failure(&rejected, "test", None),
            HostCloseFailure::Kind(PhaseFailure::Format)
        );
        assert_eq!(
            host_resume_failure(&uncertain, "test", Some(PhaseFailure::Format)),
            HostCloseFailure::Kind(PhaseFailure::Unclassified)
        );
    }

    #[test]
    fn unified_audit_scope_recovery_of_an_older_attempt_stops_without_format_repair() {
        use super::super::dispatch::PhaseFailure;
        use super::super::format_repair::RepairInvocation;
        let root = TempDir::new().unwrap();
        let task = tid(12);
        let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — older attempt\n\n## Test Results\n\n## Review Results\n"
        );
        let receipt = format!("### [{task}] 2026-12-02\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
        let mut manifest = guarded_placement_manifest(root.path());
        manifest.task = task.clone();
        manifest.phase = "audit".into();
        manifest.receipt_format = None;
        let mut repair = Some(RepairInvocation {
            invocation_id: "older-attempt".into(),
            next_round: 1,
        });
        let kind = std::cell::Cell::new(None);
        let mut placement =
            guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &kind);
        let error = placement(receipt.as_bytes()).unwrap_err();
        drop(placement);
        assert_eq!(
            error.outcome,
            dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite
        );
        assert!(
            format!("{error:?}").contains(super::super::dispatch::AUDIT_FORMAT_STALE),
            "{error:?}"
        );
        // The stop is no payload problem, so the format repair does not start again.
        assert_eq!(kind.take(), Some(PhaseFailure::Unclassified));
        assert_eq!(repair.as_ref().map(|r| r.next_round), Some(1));
        assert!(!manifest.prompt.exists());

        // An attempt that this binary opened keeps the format repair of a malformed receipt.
        manifest.receipt_format = Some(crate::commands::dispatch::AUDIT_RECEIPT_FORMAT);
        let kind = std::cell::Cell::new(None);
        let mut current =
            guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &kind);
        assert!(current(receipt.as_bytes()).is_err());
        drop(current);
        assert_eq!(kind.take(), Some(PhaseFailure::Format));
    }

    #[test]
    fn failure_kind_host_placement_step_kinds() {
        use super::super::dispatch::PhaseFailure;
        use super::super::format_repair::RepairInvocation;
        let root = TempDir::new().unwrap();
        let task = tid(11);
        let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — step kinds\n\n## Test Results\n\n## Review Results\n"
        );
        let mut manifest = guarded_placement_manifest(root.path());
        manifest.task = task.clone();
        let step_kind = |repair: Option<u8>, snapshot: &str, receipt: &[u8]| {
            let mut repair = repair.map(|next_round| RepairInvocation {
                invocation_id: "step-kinds".into(),
                next_round,
            });
            let kind = std::cell::Cell::new(None);
            let mut placement =
                guarded_host_placement(&manifest, snapshot.as_bytes(), &mut repair, &kind);
            assert!(placement(receipt).is_err());
            drop(placement);
            kind.take()
        };
        assert_eq!(
            step_kind(
                Some(1),
                &snapshot,
                b"Command: one\nResult: PASS\nCommand: two\nResult: PASS\n"
            ),
            Some(PhaseFailure::Format)
        );
        assert_eq!(
            step_kind(
                Some(3),
                &snapshot,
                b"\xef\xbb\xbfCommand: cargo test\r\nResult: PASS\r\n"
            ),
            Some(PhaseFailure::RepairRoundsExhausted)
        );
        assert_eq!(
            step_kind(None, &snapshot, b"invalid receipt"),
            Some(PhaseFailure::Format)
        );

        // The observation step keeps the kind of its typed rejection.
        let raw = host_verdict_audit_receipt(&task, "CLEAR").replace("AUDITOR", "TESTER");
        let value: Value = serde_json::from_str(
            raw.lines()
                .find_map(|line| line.strip_prefix("Pipeline Evidence:"))
                .unwrap(),
        )
        .unwrap();
        let capture = |attempt: &str| PhaseEvidenceCapture {
            run_id: "run-1".into(),
            task: task.clone(),
            phase: "test".into(),
            attempt: attempt.into(),
            prompt_sha256: "a".repeat(64),
            head_sha: "b".repeat(40),
            membership: None,
            snapshots: std::collections::BTreeMap::new(),
            workdir_observation_store: None,
        };
        let kind = |attempt: &str, raw: &str| {
            capture(attempt)
                .validate_criteria(&value, raw)
                .unwrap_err()
                .kind
        };
        assert_eq!(kind("attempt-2", &raw), PhaseFailure::Executor);
        assert_eq!(kind("attempt-1", &raw), PhaseFailure::Unclassified);
        assert_eq!(kind("attempt-1", "no evidence"), PhaseFailure::Format);
    }

    #[test]
    fn failure_kind_safety_flags_precede_kind() {
        let task = fixture_task_id();
        let unmarked = host_verdict_audit_receipt(&task, "CLEAR")
            .replace("<!-- AUDIT_REVIEW: CLEAR -->\n", "");
        for (receipt, safety_flag, kind) in [
            (
                unmarked.replace("\"security_gate\":\"pass\"", "\"security_gate\":\"fail\""),
                true,
                None,
            ),
            (
                unmarked.clone(),
                false,
                Some(pipeline::failure_triage::FailureKind::Format),
            ),
        ] {
            let (_root, path, prompt, task) = host_verdict_fixture(&receipt);
            let mut state = host_verdict_state(&task);
            let judgment = judge_phase_result(
                &mut state,
                &PhaseResultInput {
                    path: &path,
                    prompt: &prompt,
                    task: &task,
                    phase: "audit",
                    dispatched: ExitCode::Success,
                    missing_host_checkpoint: false,
                    route_digest: None,
                    mode: AttemptCloseMode::Routed,
                    attempt_id: "attempt-1",
                    dispatch_failure: None,
                },
            )
            .unwrap();
            assert_eq!(judgment.safety_flag, safety_flag, "{receipt}");
            assert_eq!(judgment.kind, kind, "{receipt}");
            assert_eq!(
                judgment.verdict == PhaseVerdict::SecurityOrProtectedPath,
                safety_flag
            );
        }
    }

    fn format_resend_record<'a>(attempt_id: &'a str, task: &'a str) -> ResendRecord<'a> {
        ResendRecord {
            attempt_id,
            kind: FORMAT_RESEND_KIND,
            task,
            phase: "test",
            attempt_log: None,
            terminal_state: Some("completed".into()),
            fix_fingerprint: None,
        }
    }

    #[test]
    fn format_resend_record_count_ignores_payload_files() {
        let root = TempDir::new().unwrap();
        let task = fixture_task_id();
        let dir = root.path().join("archive");
        write_resend_record(
            &dir,
            &format_resend_record("attempt-1", &task),
            Some(b"one"),
        )
        .unwrap();
        write_resend_record(&dir, &format_resend_record("attempt-1", &task), None).unwrap();
        write_resend_record(
            &dir,
            &format_resend_record("attempt-2", &task),
            Some(b"two"),
        )
        .unwrap();
        fs::write(dir.join("9.payload"), b"stray payload").unwrap();
        assert_eq!(resend_record_count(&dir, false), 3);
        assert_eq!(resend_record_count(&dir, true), 2);
        assert_eq!(resend_record_count(&root.path().join("missing"), true), 0);
    }

    #[test]
    fn format_resend_record_has_the_closed_key_set() {
        let root = TempDir::new().unwrap();
        let task = fixture_task_id();
        let dir = root.path().join("archive");
        let path = write_resend_record(
            &dir,
            &format_resend_record("attempt-1", &task),
            Some(b"payload"),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let keys: std::collections::BTreeSet<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, RESEND_RECORD_KEYS.into_iter().collect());
        assert_eq!(value["fix_fingerprint"], Value::Null);
        assert_eq!(value["attempt_log"], Value::Null);
        assert_eq!(value["kind"], "format-resend");
        assert_eq!(value["payload_bytes"], 7);
        assert_eq!(fs::read(dir.join("1.payload")).unwrap(), b"payload");
        assert_eq!(
            resend_archive_dir(
                &root.path().join(".dev/pipeline/scope/coordinator.json"),
                &task,
                FORMAT_RESEND_KIND,
                "test",
                0
            ),
            root.path()
                .join(".dev/pipeline/scope")
                .join(&task)
                .join("format-resend/test/attempt-1")
        );
    }

    #[test]
    fn format_resend_host_rejection_action_is_decided_by_kind() {
        use super::super::dispatch::PhaseFailure;
        let format = HostCloseFailure::Kind(PhaseFailure::Format);
        for count in [0, 1] {
            assert_eq!(
                host_rejection_action(&format, count, "test"),
                HostRejectionAction::WriteRecord
            );
        }
        assert_eq!(
            host_rejection_action(&format, 2, "test"),
            HostRejectionAction::Stop("format-repair:test".into())
        );
        assert_eq!(
            host_rejection_action(
                &HostCloseFailure::Kind(PhaseFailure::RepairRoundsExhausted),
                0,
                "audit"
            ),
            HostRejectionAction::Stop("format-repair-exhausted:audit".into())
        );
        for kind in [
            HostCloseFailure::Kind(PhaseFailure::Unclassified),
            HostCloseFailure::BoundaryRoute,
        ] {
            assert_eq!(
                host_rejection_action(&kind, 0, "test"),
                HostRejectionAction::None
            );
        }
    }

    #[test]
    fn format_resend_seq_is_count_plus_one() {
        let root = TempDir::new().unwrap();
        let task = fixture_task_id();
        let dir = root.path().join("archive");
        let first =
            write_resend_record(&dir, &format_resend_record("attempt-1", &task), None).unwrap();
        let second =
            write_resend_record(&dir, &format_resend_record("attempt-2", &task), None).unwrap();
        assert_eq!(first, dir.join("1.record.json"));
        assert_eq!(second, dir.join("2.record.json"));
        // A record whose file name already exists fails and keeps the old bytes.
        fs::remove_file(&first).unwrap();
        let kept = fs::read(&second).unwrap();
        assert!(
            write_resend_record(&dir, &format_resend_record("attempt-3", &task), None).is_err()
        );
        assert_eq!(fs::read(&second).unwrap(), kept);
    }

    #[test]
    fn executor_redispatch_backfill_requires_dead_owner_and_no_record() {
        use AttemptOwnership::{Dead, Live, Unknown};
        assert!(backfill_applies(Dead, false, false, false));
        assert!(!backfill_applies(Unknown, false, false, false));
        assert!(!backfill_applies(Live, false, false, false));
        assert!(!backfill_applies(Dead, true, false, false));
        assert!(!backfill_applies(Dead, false, true, false));
        let root = TempDir::new().unwrap();
        let task = fixture_task_id();
        let coordinator = root.path().join("scope/coordinator.json");
        assert!(!attempt_has_record(
            &coordinator,
            &task,
            "test",
            0,
            "attempt-1"
        ));
        for kind in [FORMAT_RESEND_KIND, EXECUTOR_REDISPATCH_KIND] {
            let dir = resend_archive_dir(&coordinator, &task, kind, "test", 0);
            let id = format!("attempt-{kind}");
            write_resend_record(&dir, &format_resend_record(&id, &task), None).unwrap();
            assert!(attempt_has_record(&coordinator, &task, "test", 0, &id));
        }
        assert!(!attempt_has_record(
            &coordinator,
            &task,
            "test",
            0,
            "attempt-1"
        ));
    }

    #[test]
    fn executor_redispatch_backfill_redispatches_only_with_proof() {
        for custody in [false, true] {
            for windows in [false, true] {
                assert!(backfill_redispatch_allowed(true, custody, windows));
            }
        }
        assert!(backfill_redispatch_allowed(false, true, true));
        assert!(!backfill_redispatch_allowed(false, false, true));
        assert!(!backfill_redispatch_allowed(false, true, false));
        assert!(!backfill_redispatch_allowed(false, false, false));
    }

    fn backfill_fixture(root: &Path) -> (PathBuf, CoordinatorState) {
        let task = fixture_task_id();
        let coordinator = root.join("scope/coordinator.json");
        fs::create_dir_all(coordinator.parent().unwrap()).unwrap();
        let mut state = CoordinatorState::new_legacy("scope", "a".repeat(64), task, "test");
        state.claim_attempt("dead-attempt".into()).unwrap();
        state.bind_process(999_999, None).unwrap();
        (coordinator, state)
    }

    #[test]
    fn executor_redispatch_backfill_without_proof_records_then_refuses() {
        let root = TempDir::new().unwrap();
        let (coordinator, mut state) = backfill_fixture(root.path());
        let attempt = state.active_attempt.clone().unwrap();
        let error = backfill_dead_attempt(&coordinator, &mut state, &attempt, None, true, false)
            .unwrap_err();
        assert!(error.contains("attempt-owner-unknown"), "{error}");
        assert!(state.active_attempt.is_some());
        assert!(!coordinator.exists());
        let dir = resend_archive_dir(
            &coordinator,
            &state.task_id,
            EXECUTOR_REDISPATCH_KIND,
            "test",
            0,
        );
        assert_eq!(resend_record_count(&dir, true), 1);
        let record: Value =
            serde_json::from_slice(&fs::read(dir.join("1.record.json")).unwrap()).unwrap();
        assert_eq!(record["terminal_state"], "owner-dead");
        assert_eq!(record["payload_bytes"], 0);
    }

    #[test]
    fn executor_redispatch_completed_log_is_never_backfilled() {
        assert!(!backfill_applies(
            AttemptOwnership::Dead,
            false,
            false,
            true
        ));
    }

    #[test]
    fn executor_redispatch_backfill_state_without_log_is_owner_dead() {
        assert_eq!(backfill_terminal_state(None), "owner-dead");
        assert_eq!(backfill_terminal_state(Some("timeout")), "timeout");
    }

    #[test]
    fn executor_redispatch_host_rejection_action_for_executor_kind() {
        use super::super::dispatch::PhaseFailure;
        let executor = HostCloseFailure::Kind(PhaseFailure::Executor);
        for count in [0, 1] {
            assert_eq!(
                host_rejection_action(&executor, count, "test"),
                HostRejectionAction::WriteRecord
            );
        }
        assert_eq!(
            host_rejection_action(&executor, 2, "test"),
            HostRejectionAction::Stop("executor-failure:test".into())
        );
    }

    #[test]
    fn executor_redispatch_owner_dead_is_not_redispatchable() {
        assert!(!super::super::dispatch::REDISPATCHABLE_TERMINAL_STATES
            .contains(&OWNER_DEAD_TERMINAL_STATE));
    }

    #[test]
    fn executor_redispatch_backfill_at_budget_stops() {
        use pipeline::failure_triage::FailureDisposition;
        assert_eq!(
            backfill_disposition(1),
            FailureDisposition::ExecutorRedispatchSameRole
        );
        assert_eq!(
            backfill_disposition(2),
            FailureDisposition::ExecutorFailureStop
        );
    }

    #[test]
    fn unified_prompt_size_only_a_lone_size_failure_lets_a_resumed_converge_go_on() {
        let receipt = |rows: &[(&str, &str)]| {
            let mut text = String::from(
                "overall: fail\n\n| check | state | command | summary |\n| --- | --- | --- | --- |\n",
            );
            for (name, state) in rows {
                text.push_str(&format!("| {name} | {state} | — | detail |\n"));
            }
            text
        };
        let alone = receipt(&[
            ("tasks", "pass"),
            ("advice", "advisory"),
            ("prompt-size", "fail"),
        ]);
        assert!(super::preflight_fails_only_prompt_size(&alone));
        for rows in [
            &[("prompt-size", "fail"), ("workflow-not-done", "fail")][..],
            &[("wrong-plan-guard", "not-run"), ("prompt-size", "fail")],
            &[("workflow-not-done", "fail"), ("prompt-size", "pass")],
            &[("prompt-size", "pass")],
            &[],
        ] {
            assert!(
                !super::preflight_fails_only_prompt_size(&receipt(rows)),
                "{rows:?}"
            );
        }
    }

    #[test]
    fn unified_prompt_size_a_resumed_converge_stops_with_the_size_reason() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let task = fixture_task_id();
        let write = |path: &str, body: &str| {
            let target = repo.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, body).unwrap();
        };
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(repo.path())
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=no-hooks-here",
                ])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        let probe = task.replacen('T', "TP", 1);
        let prompt_body = |workflow: &str| {
            let body = format!(
                "# Plan Prompt: Size\n\n## Tasks\n\n- [ ] {task} — Task goal description.\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `src/size.rs`\n  - Change: Close the task.\n  - Acceptance: The task closes.\n\n## Status\n\nWorkflow: {workflow}\nCurrent Task: {task}\nTask Final Commit: —\n\n## Review Results\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | cargo test -p gal-cli size | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | unit | Size probe | {task} |\n\n## Debug Log\n\n"
            );
            let padding = super::super::prompt_check::PROMPT_RUNTIME_LIMIT + 1 - body.len();
            body + &"x".repeat(padding)
        };
        let prompt = ".dev/plans/size.prompt.md";
        write(".gitignore", ".dev/pipeline/\n");
        write(
            ".dev/state.md",
            "# State\n\n| size | .dev/plans/size.prompt.md |\n",
        );
        write(".dev/plans/size.md", "# Plan: Size\n");
        write(prompt, &prompt_body("IMPLEMENT"));
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);

        let root = repo.path().join(".dev/pipeline/size");
        std::fs::create_dir_all(&root).unwrap();
        let coordinator = root.join("coordinator.json");
        let converge_receipt = root.join(format!("{task}-converge.receipt.md"));
        let worktree = std::fs::canonicalize(repo.path()).unwrap();
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let binding = super::coordinator_execution_binding("size", &worktree, &executable).unwrap();
        let arrange = |workflow: &str| {
            write(prompt, &prompt_body(workflow));
            let hash = super::digest(&std::fs::read(repo.path().join(prompt)).unwrap());
            let mut state = CoordinatorState::new_legacy("size", &hash, &task, "converge");
            state.profile = ContinuationProfile::CodexStopV1;
            state.guarded_entry(binding.clone()).unwrap();
            state.revision = 1;
            state.next_action = NextAction::StartTask {
                task_id: task.clone(),
                phase: "converge".into(),
            };
            std::fs::write(&coordinator, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
            let _ = std::fs::remove_file(&converge_receipt);
        };
        let resume = || {
            let args = [
                "pipeline",
                "--require-codex-stop-v1",
                prompt,
                "--resume",
                "--task",
                &task,
                "--phase",
                "converge",
            ]
            .map(str::to_owned);
            let exit = super::super::dispatch::cmd_pipeline(&args);
            let state: CoordinatorState =
                serde_json::from_slice(&std::fs::read(&coordinator).unwrap()).unwrap();
            let preflight: String = std::fs::read_dir(&root)
                .unwrap()
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("resume-preflight-")
                })
                .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
                .collect();
            (exit, state, preflight)
        };
        let saved: Vec<_> = ["HOME", "USERPROFILE"]
            .map(|name| (name, std::env::var_os(name)))
            .into();
        let old = std::env::current_dir().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("USERPROFILE", home.path());
        std::env::set_current_dir(repo.path()).unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Another failed preflight row keeps the stop of the entry latch.
            arrange("DONE");
            let (exit, state, preflight) = resume();
            assert_ne!(exit, super::ExitCode::Success);
            assert!(preflight.contains("| prompt-size | fail |"), "{preflight}");
            assert!(!converge_receipt.exists(), "{preflight}");
            assert!(
                !matches!(state.next_action, NextAction::Blocked { .. }),
                "{state:?}"
            );
            for entry in std::fs::read_dir(&root).unwrap().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("resume-preflight-")
                {
                    std::fs::remove_file(entry.path()).unwrap();
                }
            }

            arrange("IMPLEMENT");
            let (exit, state, preflight) = resume();
            assert_ne!(exit, super::ExitCode::Success);
            assert!(preflight.contains("overall: fail"), "{preflight}");
            let receipt = std::fs::read_to_string(&converge_receipt)
                .unwrap_or_else(|error| panic!("{error}: {preflight}"));
            assert!(
                receipt.contains("overall: fail")
                    && receipt.contains("human-required reason prompt-size-exceeded"),
                "{receipt}"
            );
            assert_eq!(
                state.next_action,
                NextAction::Blocked {
                    reason: "prompt-size-exceeded".into()
                },
                "{preflight}"
            );
        }));
        std::env::set_current_dir(old).unwrap();
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn report_lifecycle_driver_records_the_terminal_without_archiving() {
        use super::super::report_capture::{
            associate_run, request_terminal_archive, ArchiveIdentity,
        };
        let blocked = |reason: &str| NextAction::Blocked {
            reason: reason.into(),
        };
        let design = blocked("design-defect:gate=contract");
        assert_eq!(final_outcome(Some(&design), true), Some("design-defect"));
        assert_eq!(final_outcome(Some(&design), false), None);
        assert_eq!(
            final_outcome(Some(&NextAction::Complete), false),
            Some("goal-verified")
        );
        for resumable in [
            "retry-limit-exhausted",
            "executor-failure:test",
            "format-repair:test",
            "security-or-protected-path-finding",
        ] {
            assert_eq!(final_outcome(Some(&blocked(resumable)), true), None);
        }

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            assert!(std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        let prompt = root.join(".dev/plans/driver.prompt.md");
        std::fs::write(&prompt, "# Driver\n").unwrap();
        let receipt = root.join(".dev/pipeline/driver/preflight.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "run_id: driver-run\n").unwrap();
        let common = super::super::usage::git_common_dir_in(&root).unwrap();
        associate_run(&common, &receipt, "driver-run", "op-00000000000000d1").unwrap();

        let recorded = || {
            pipeline::report::EvidenceStore::open(&common)
                .unwrap()
                .read("driver-run", "pipeline-terminal")
        };
        // Without a handback receipt of the same decision the driver records nothing.
        record_final_outcome(&root, &prompt, "driver-run", "design-defect");
        assert!(recorded().is_err());
        let handback = receipt.with_file_name("pipeline-handback-check.receipt.md");
        let observe = |run: &str, event_id: &str, text: &str| {
            let content = serde_json::json!({"request":{"command":"pipeline-handback-check"},
                "detail":{"receipt_text":text}});
            pipeline::report::EvidenceStore::open(&common)
                .unwrap()
                .publish(&pipeline::report::EvidenceRecord {
                    schema_version: 1,
                    event_id: event_id.into(),
                    operation_id: "op-00000000000000d2".into(),
                    run_id: run.into(),
                    plan_generation: None,
                    task_id: None,
                    attempt_id: None,
                    parent_attempt_id: None,
                    phase: "pipeline".into(),
                    source_kind: "transition".into(),
                    source_version: "1".into(),
                    recorded_at_unix_ms: 1,
                    content_hash: pipeline::usage::digest_bytes(
                        &serde_json::to_vec(&content).unwrap(),
                    ),
                    content,
                })
                .unwrap();
        };
        std::fs::write(&handback, "decision: continue\n").unwrap();
        observe("driver-run", "continued", "decision: continue\n");
        record_final_outcome(&root, &prompt, "driver-run", "design-defect");
        assert!(recorded().is_err());
        // A receipt that only another run observed does not belong to this run.
        std::fs::write(&handback, "decision: design-defect\n").unwrap();
        observe("earlier-run", "earlier", "decision: design-defect\n");
        record_final_outcome(&root, &prompt, "driver-run", "design-defect");
        assert!(recorded().is_err());
        observe("driver-run", "stopped", "decision: design-defect\n");
        record_final_outcome(&root, &prompt, "driver-run", "design-defect");
        assert_eq!(recorded().unwrap().content["outcome"], "design-defect");
        let evidences = root.join(".dev/reports/evidences");
        assert!(!evidences.exists());
        assert!(receipt.exists());

        // The archive did not follow the record, so it is requested.
        let identity = ArchiveIdentity::Run("driver-run".into());
        let (archive, cleanup) =
            request_terminal_archive(&root, &prompt, &identity, false).unwrap();
        assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
        assert!(archive.path.is_file());
        assert!(!receipt.exists());
        assert_eq!(std::fs::read_dir(&evidences).unwrap().count(), 1);
    }
}
