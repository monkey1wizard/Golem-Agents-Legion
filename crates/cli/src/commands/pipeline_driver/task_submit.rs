use super::*;

/// Validate a task-quality receipt against its prompt and convention, then
/// consume it. The receipt must bind to HEAD.
pub(super) fn submit_task_quality(
    state: &mut CoordinatorState,
    root: &Path,
    receipt: CheckpointReceipt,
    head: &str,
) -> Result<(), String> {
    let prompt_path = root
        .parent()
        .and_then(|_| pipeline::support::worktree_root::current_worktree_root().ok())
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
pub(super) fn submit_boundary_widening(
    custody: &OperationCustody,
    state: &mut CoordinatorState,
    root: &Path,
    receipt: CheckpointReceipt,
    head: &str,
) -> Result<(), String> {
    let worktree = pipeline::support::worktree_root::current_worktree_root()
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
    let boundary = crate::commands::boundary_check::cmd_boundary_check(&boundary_args);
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
pub(super) fn is_ancestor(worktree: &Path, commit: &str, head: &str) -> bool {
    std::process::Command::new("git")
        .current_dir(worktree)
        .args(["merge-base", "--is-ancestor", commit, head])
        .status()
        .is_ok_and(|status| status.success())
}

/// Apply the retry floor and report whether the retry ceiling blocks a provider
/// start. A blocked result sets `Blocked { reason: "retry-limit-exhausted" }`
/// but leaves persistence to the caller.
pub(super) fn retry_ceiling_blocks(state: &mut CoordinatorState) -> bool {
    state.retry.max_attempts = state.retry.max_attempts.max(3);
    if state.retry.max_attempts > 0 && state.retry.attempt >= state.retry.max_attempts {
        state.next_action = NextAction::Blocked {
            reason: "retry-limit-exhausted".into(),
        };
        return true;
    }
    false
}

pub(super) fn queue_test_verification(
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
        crate::commands::documentation_verification::request_checkpoint(
            custody, state, repo, prompt, &text, task,
        )?;
    }
    Ok(())
}
