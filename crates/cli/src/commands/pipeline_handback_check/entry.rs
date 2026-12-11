use super::*;

/// Extra receipt lines of a coordinator stop: the archive directory, the
/// unknown safety state of `gal-defect`, and an open host attempt.
pub(super) fn coordinator_stop_lines(
    repo: &Path,
    state: &CoordinatorState,
    decision: &str,
    reason: &str,
) -> String {
    if !matches!(decision, "format-repair" | "gal-defect") {
        return String::new();
    }
    let mut lines = String::new();
    let archive = stop_archive_dir(
        &state.plan_scope,
        &state.task_id,
        reason,
        state.retry.attempt,
    )
    .filter(|dir| repo.join(dir).is_dir())
    .unwrap_or_else(|| "none".into());
    lines.push_str(&format!("archive_dir: {archive}\n"));
    if decision == "gal-defect" {
        lines.push_str("safety_state: unknown\n");
    }
    if state.active_attempt.is_some() && state.has_pending_host_checkpoint() {
        lines.push_str("host_attempt: open\n");
    }
    lines
}

pub(crate) fn cmd_pipeline_handback_check(args: &[String]) -> ExitCode {
    let rest = args.iter().skip(1).cloned().collect::<Vec<_>>();
    let parsed = parse_args(&rest).ok();
    let repo = std::env::current_dir()
        .ok()
        .map(|cwd| resolve_worktree_root(&cwd));
    let mut observation = parsed.as_ref().zip(repo.as_ref()).and_then(|(parsed, repo)| {
        crate::commands::report_capture::PipelineObservation::start(repo, &parsed.prompt,
            serde_json::json!({"command":"pipeline-handback-check", "prompt":parsed.prompt, "receipt":parsed.receipt}))
    });
    let result = pipeline_handback_check(args, &mut observation);
    if let Some(observation) = observation {
        let receipt = parsed
            .as_ref()
            .and_then(|parsed| std::fs::read_to_string(&parsed.receipt).ok());
        observation.finish(result, serde_json::json!({"receipt_text":receipt,"outcome":if result == ExitCode::Success { "accepted" } else { "refused" }}));
    }
    if let (Some(parsed), Some(repo)) = (parsed.as_ref(), repo.as_ref()) {
        archive_final_handback(repo, &parsed.prompt, &parsed.receipt);
    }
    result
}

/// Archives the run that the receipt of this call ends. It runs after the last observation, so the
/// archive holds that receipt. A resumable decision archives nothing, and the decision keeps its
/// exit code whether or not the archive succeeds.
pub(super) fn archive_final_handback(repo: &Path, prompt: &Path, receipt: &Path) {
    use crate::commands::report_capture::{
        archive_pipeline_terminal, latest_scope_run, record_pipeline_terminal,
        report_terminal_archive, ArchiveIdentity,
    };
    let Some(scope) = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
    else {
        return;
    };
    let scope_receipt = repo
        .join(".dev/pipeline")
        .join(scope)
        .join("pipeline-handback-check.receipt.md");
    // A call that wrote no receipt ends nothing.
    let Ok(written) = std::fs::canonicalize(receipt) else {
        return;
    };
    // Only the receipt at the scope path can end the run. The notice goes to standard output,
    // because a successful check with another receipt path keeps standard error empty.
    if std::fs::canonicalize(&scope_receipt).ok().as_ref() != Some(&written) {
        println!("pipeline archive skipped: receipt is not at the scope receipt path");
        return;
    }
    let Ok(text) = std::fs::read_to_string(written) else {
        return;
    };
    let Some(outcome) = text
        .lines()
        .find_map(|line| line.strip_prefix("decision: "))
        .filter(|decision| matches!(*decision, "goal-verified" | "design-defect"))
    else {
        return;
    };
    // A replayed receipt has no live preflight receipt: that run is already archived.
    let live = repo
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");
    if !live.is_file() {
        return;
    }
    let run = match latest_scope_run(repo, scope) {
        Ok(Some(run)) => run,
        Ok(None) => {
            println!("pipeline archive skipped: no run association at this scope");
            return;
        }
        Err(error) => {
            eprintln!("pipeline archive failed: {error}");
            eprintln!("retry: gal pipeline-handback-check {}", prompt.display());
            return;
        }
    };
    if let Err(error) = record_pipeline_terminal(repo, prompt, &run, outcome) {
        eprintln!("pipeline archive failed: {error}");
        eprintln!("run_id: {run}");
        eprintln!("retry: gal pipeline-handback-check {}", prompt.display());
        return;
    }
    let identity = ArchiveIdentity::Run(run);
    let result = archive_pipeline_terminal(repo, &identity);
    report_terminal_archive(prompt, &identity, result);
}

pub(super) fn pipeline_handback_check(
    args: &[String],
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> ExitCode {
    let rest = args.iter().skip(1).cloned().collect::<Vec<_>>();
    let parsed = match parse_args(&rest) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("gal pipeline-handback-check: {e}");
            return if e.starts_with("receipt scope resolution:") {
                ExitCode::Error
            } else {
                ExitCode::Usage
            };
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(x) => x,
        Err(_) => return ExitCode::Error,
    };
    let repo = resolve_worktree_root(&cwd);
    let canonical = match canonical_prompt(&parsed.prompt, &cwd) {
        Ok(x) => x,
        Err(e) => {
            if let Err(remove_error) = std::fs::remove_file(&parsed.receipt) {
                if remove_error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!(
                        "gal pipeline-handback-check: failed to remove previous receipt: {remove_error}"
                    );
                    return ExitCode::Error;
                }
            }
            eprintln!("gal pipeline-handback-check: {e}");
            return ExitCode::Usage;
        }
    };
    if let Err(error) = std::fs::remove_file(&parsed.receipt) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("gal pipeline-handback-check: failed to remove previous receipt: {error}");
            return ExitCode::Error;
        }
    }
    let scope = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"));
    if let Some(scope) = scope {
        match replay_archived_handback(&repo, scope, &parsed.receipt) {
            Ok(false) => {}
            Ok(true) => return ExitCode::Success,
            Err(error) => {
                eprintln!("gal pipeline-handback-check: {error}");
                return ExitCode::Error;
            }
        }
    }
    let coordinator = scope.map(|scope| {
        repo.join(".dev/pipeline")
            .join(scope)
            .join("coordinator.json")
    });
    let coordinator_state = match coordinator.as_ref().filter(|path| path.exists()) {
        Some(path) => match std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CoordinatorState>(&bytes).ok())
        {
            Some(state) => Some(state),
            None => {
                eprintln!("gal pipeline-handback-check: coordinator malformed");
                return ExitCode::Error;
            }
        },
        None => None,
    };
    let guarded = coordinator_state.as_ref().is_some_and(|state| {
        state
            .activation_digest
            .as_ref()
            .is_some_and(|digest| !digest.trim().is_empty())
    });
    if guarded
        && coordinator_state
            .as_ref()
            .is_some_and(|state| state.profile != ContinuationProfile::CodexStopV1)
    {
        eprintln!("gal pipeline-handback-check: guarded coordinator profile mismatch");
        return ExitCode::Error;
    }
    let executable = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok());
    let executable_hash = executable
        .as_ref()
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
    let worktree = std::fs::canonicalize(&repo).ok();
    let execution_digest = if guarded {
        let binding = match coordinator_state
            .as_ref()
            .and_then(|state| state.execution_binding.as_ref())
        {
            Some(binding) => binding,
            None => {
                eprintln!("gal pipeline-handback-check: coordinator binding missing");
                return ExitCode::Error;
            }
        };
        let expected_scope = format!("coordinator:{}", scope.unwrap_or_default());
        let binding_matches = !(binding.binding_scope != expected_scope
            || Some(binding.executable_path.as_str())
                != executable
                    .as_ref()
                    .map(|path| binding_path_text(path))
                    .as_deref()
            || Some(binding.executable_sha256.as_str()) != executable_hash.as_deref()
            || Some(binding.worktree_root.as_str())
                != worktree
                    .as_ref()
                    .map(|path| binding_path_text(path))
                    .as_deref());
        if let Some(observation) = observation.as_mut() {
            observation.invariant("inv-authorization-binding", binding_matches);
        }
        if !binding_matches {
            eprintln!("gal pipeline-handback-check: coordinator execution identity mismatch");
            return ExitCode::Error;
        }
        match binding.digest() {
            Ok(digest) => digest,
            Err(_) => return ExitCode::Error,
        }
    } else {
        match (scope, executable_hash.as_deref()) {
            (Some(scope), Some(executable_hash)) => format!(
                "{:x}",
                Sha256::digest(format!("standalone:{scope}\n{executable_hash}").as_bytes())
            ),
            _ => {
                eprintln!("gal pipeline-handback-check: executable identity unavailable");
                return ExitCode::Error;
            }
        }
    };
    let binding_scope = if guarded {
        format!("coordinator:{}", scope.unwrap_or_default())
    } else {
        "standalone".to_string()
    };
    // The handback replay is part of finalize, so it accepts a verified rebind.
    let execution_binding_sha256 =
        match crate::commands::report_capture::receipt_envelope_for_finalize(
            Some(&binding_scope),
            Some(&canonical),
        ) {
            Ok(envelope) => envelope.execution_binding_sha256,
            Err(error) => {
                eprintln!("gal pipeline-handback-check: {error}");
                return ExitCode::Error;
            }
        };
    let mut guarded_state = if guarded {
        let coordinator = coordinator.as_ref().expect("guarded coordinator path");
        let journal = coordinator.with_file_name("projection-journal.json");
        if journal.exists() {
            if let Err(error) = crate::commands::report_capture::recover_run_journal(&journal) {
                eprintln!(
                    "gal pipeline-handback-check: pending projection journal recovery failed: {error}"
                );
                return ExitCode::Error;
            }
        }
        let state: CoordinatorState = match std::fs::read(coordinator)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            Some(state) => state,
            None => return ExitCode::Error,
        };
        if state.profile == ContinuationProfile::CodexStopV1 {
            Some(state)
        } else {
            None
        }
    } else {
        None
    };
    if let (Some(state), Some(path)) = (guarded_state.as_mut(), coordinator.as_ref()) {
        let receipt_path = path.with_file_name("orchestrator-receipt.json");
        // Only a pending GoalBackward checkpoint consumes its receipt here.
        // Any other kind leaves the receipt on disk and the coordinator unwritten.
        let pending_goal_backward = state
            .checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.kind == CheckpointKind::GoalBackward);
        if receipt_path.exists() && pending_goal_backward {
            let receipt: CheckpointReceipt = match std::fs::read(&receipt_path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
            {
                Some(receipt) => receipt,
                None => return ExitCode::Error,
            };
            let current_head = match git_head(&repo) {
                Ok(head) => head,
                Err(_) => return ExitCode::Error,
            };
            if receipt.revision != state.revision
                || receipt.commit.as_deref() != Some(current_head.as_str())
            {
                if let Some(observation) = observation.as_mut() {
                    observation.invariant("inv-authorization-binding", false);
                }
                return ExitCode::Error;
            }
            // An unreadable prompt leaves AUDIT required.
            let prompt_text = std::fs::read_to_string(&canonical).unwrap_or_default();
            let consumed = crate::commands::documentation_verification::consume_audit_checkpoint(
                state,
                &repo,
                &prompt_text,
                receipt,
            );
            if let Some(observation) = observation.as_mut() {
                match &consumed {
                    Ok(_) => observation.invariant("inv-authorization-binding", true),
                    Err(
                        pipeline::coordinator::CoordinatorError::ReceiptBindingMismatch
                        | pipeline::coordinator::CoordinatorError::CheckpointMismatch,
                    ) => observation.invariant("inv-authorization-binding", false),
                    Err(pipeline::coordinator::CoordinatorError::InvalidTransition(_)) => {
                        observation.invariant("inv-allowed-edge", false)
                    }
                    _ => {}
                }
            }
            if consumed.is_err() {
                return ExitCode::Error;
            }
            let bytes = match serde_json::to_vec_pretty(state) {
                Ok(bytes) => bytes,
                Err(_) => return ExitCode::Error,
            };
            if crate::commands::report_capture::atomic_write(path, &bytes).is_err()
                || std::fs::remove_file(&receipt_path).is_err()
            {
                return ExitCode::Error;
            }
        }
    }
    let prompt = match std::fs::read_to_string(&canonical) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("gal pipeline-handback-check: {e}");
            return ExitCode::Usage;
        }
    };
    let (mut tuple, bindings) = classify(
        &canonical,
        &prompt,
        &repo,
        parsed.stop_at.as_deref(),
        &execution_digest,
        &execution_binding_sha256,
    );
    let blocked_reason = guarded_state
        .as_ref()
        .and_then(|state| match &state.next_action {
            pipeline::coordinator::NextAction::Blocked { reason } => Some(reason.clone()),
            _ => None,
        });
    if let Some(stop) = blocked_reason.as_deref().and_then(coordinator_stop_tuple) {
        if design_stop_can_override(&tuple) {
            tuple = stop;
        }
    }
    let stop_lines = match (guarded_state.as_ref(), blocked_reason.as_deref()) {
        (Some(state), Some(reason)) => {
            coordinator_stop_lines(&repo, state, &tuple.decision, reason)
        }
        _ => String::new(),
    };
    let stop_lines = format!(
        "{stop_lines}{}",
        handback_audit_line(&canonical, &prompt, parsed.stop_at.as_deref())
    );
    if !DECISIONS.contains(&tuple.decision.as_str())
        || (tuple.voluntary_response_authorized && tuple.decision == "continue")
        || !valid_continue_action(&tuple.decision, &tuple.continue_action)
    {
        return ExitCode::Error;
    }
    if let Some(parent) = parsed.receipt.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let typed_action = guarded_state
        .as_ref()
        .and_then(|state| serde_json::to_string(&state.next_action).ok());
    let revision = guarded_state.as_ref().map(|state| state.revision);
    let commit = guarded_state
        .as_ref()
        .and_then(|state| state.checkpoint.as_ref())
        .and_then(|checkpoint| checkpoint.commit.as_deref());
    let mut receipt_tuple = tuple.clone();
    // The two new coordinator stops keep `continue_action: none` in the receipt.
    if let Some(action) = typed_action
        .as_deref()
        .filter(|_| !matches!(tuple.decision.as_str(), "format-repair" | "gal-defect"))
    {
        receipt_tuple.continue_action = action.to_string();
    }
    let raw = std::fs::read(&canonical).unwrap_or_default();
    let handback = render(
        &receipt_tuple,
        &bindings,
        typed_action.as_deref(),
        revision,
        commit,
    );
    let handback = handback.replacen(
        "repair_context_authority: none\n",
        &format!("repair_context_authority: none\n{stop_lines}"),
        1,
    );
    let handback = format!(
        "{}{}{}",
        handback,
        crate::commands::finalize_check::render_repair_dispositions_for_target(
            &[],
            "handback",
            "continuation",
            &canonical,
            &raw,
            None
        ),
        crate::commands::report_capture::criterion_observations(&repo, &canonical, None)
    );
    if std::fs::write(&parsed.receipt, handback).is_err() {
        return ExitCode::Error;
    }
    // The produced decision ends legacy and guarded runs alike. No guarded driver step marks
    // completion, so this is where a verified goal ends a guarded run.
    if let (Some(observation), Some(stop)) = (observation.as_mut(), handback_termination(&tuple)) {
        observation.terminate_pipeline(stop);
    }
    // LegacyInteractive keeps its v1 authorization-based exit contract.
    // CodexStopV1 reports successful classification independently.
    if guarded_state.is_some() || tuple.voluntary_response_authorized {
        ExitCode::Success
    } else {
        ExitCode::Error
    }
}
