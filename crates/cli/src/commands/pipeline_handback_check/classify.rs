use super::*;

pub(super) fn classify(
    prompt_path: &Path,
    prompt: &str,
    repo: &Path,
    stop_at: Option<&str>,
    execution_digest: &str,
    execution_binding_sha256: &str,
) -> (HandbackTuple, String) {
    let executable_path = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .map(|path| binding_path_text(&path))
        .unwrap_or_default();
    let executable_sha256 = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
        .unwrap_or_default();
    let identity = BindingIdentity {
        prompt_hash: sha256(prompt_path).unwrap_or_default(),
        head: git_head(repo).unwrap_or_default(),
        executable_path,
        executable_sha256,
        execution_digest: execution_digest.to_string(),
        execution_binding_sha256: execution_binding_sha256.to_string(),
    };
    let goal_binding: GoalBindingResult = evaluate_goal_binding(prompt_path, prompt, repo);
    let checked = checked_task_ids(prompt);
    let unchecked = pipeline::receipt::task_checkbox_projection(prompt).unchecked;
    let current = match current_task_value(prompt) {
        CurrentTaskValue::Active(x) => x,
        CurrentTaskValue::Cleared => "—".to_string(),
        CurrentTaskValue::Missing => "<missing>".to_string(),
    };
    let last = match &current[..] {
        "—" | "<missing>" => checked
            .iter()
            .next_back()
            .cloned()
            .unwrap_or_else(|| "none".to_string()),
        active => active.to_string(),
    };
    let task_for_action = unchecked
        .first()
        .cloned()
        .unwrap_or_else(|| "none".to_string());
    let all_tasks = checked
        .iter()
        .chain(unchecked.iter())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let host_evidence_issues = host_dispatch_evidence(prompt_path, prompt, repo);
    let degraded = degraded_phases(prompt_path, repo);
    let finish = |tuple, receipt| {
        let mut receipt = annotate_host_dispatch_evidence(receipt, &host_evidence_issues);
        if host_evidence_issues.is_empty() {
            for line in &degraded {
                receipt.push_str(&format!("\n{line}"));
            }
        }
        (tuple, receipt)
    };
    let stop_at_state = stop_at.map(|target| {
        if !task_id(target) || !all_tasks.contains(target) {
            StopAtState::Invalid
        } else if !checked.contains(target) {
            StopAtState::Pending
        } else if !convergence(prompt_path, prompt, repo, target)
            || !matches!(current_task_value(prompt), CurrentTaskValue::Cleared)
        {
            StopAtState::Stale
        } else {
            StopAtState::Reached
        }
    });
    if stop_at_state == Some(StopAtState::Reached) {
        return finish(
            ("stop-at", "none", true, NO_CONTINUE_ACTION).into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    if retry_ceiling(prompt, &last) {
        return finish(
            ("retry-ceiling", "none", true, NO_CONTINUE_ACTION).into(),
            format!(
                "prompt_sha256: {}\nhead: {}",
                identity.prompt_hash, identity.head
            ),
        );
    }
    for reason in HUMAN_REASONS {
        let phase = match reason {
            "security-protected-path" => "AUDIT",
            "goal-gaps-blocked" => "VERIFY",
            "head-drift" => "CONVERGE",
            "boundary-scope-decision" => "BOUNDARY",
            _ => "CONVERGE",
        };
        if valid_human(prompt, reason, &last, phase, &identity.head) {
            return finish(
                ("human-required", reason, true, NO_CONTINUE_ACTION).into(),
                binding_text(
                    repo,
                    prompt_path,
                    &identity,
                    prompt,
                    &unchecked,
                    &current,
                    &goal_binding,
                ),
            );
        }
    }
    if let (Some(target), Some(StopAtState::Invalid)) = (stop_at, stop_at_state) {
        return finish(
            (
                "continue",
                "none",
                false,
                format!("repair-stop-at-target {target}"),
            )
                .into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    if let (Some(target), Some(StopAtState::Stale)) = (stop_at, stop_at_state) {
        return finish(
            (
                "continue",
                "none",
                false,
                format!("repair-stop-at-convergence {target}"),
            )
                .into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    if !unchecked.is_empty() {
        let action = if task_for_action == "none" {
            RUN_GOAL_BACKWARD_VERIFICATION.to_string()
        } else if let (Some(target), Some(StopAtState::Pending)) = (stop_at, stop_at_state) {
            format!("/gal pipeline <prompt> from {task_for_action} stop-at {target}")
        } else {
            format!("/gal pipeline <prompt> from {task_for_action}")
        };
        return finish(
            ("continue", "none", false, action).into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    let bound_goal = goal_binding.passed()
        && host_evidence_issues.is_empty()
        && crate::commands::converge_check::terminal_checks(repo, prompt_path, prompt)
            .iter()
            .all(|check| check.state == CheckState::Pass);
    let decision = if bound_goal {
        "goal-verified"
    } else {
        "continue"
    };
    let action = if bound_goal {
        NO_CONTINUE_ACTION
    } else {
        RUN_GOAL_BACKWARD_VERIFICATION
    };
    finish(
        (decision, "none", bound_goal, action).into(),
        binding_text(
            repo,
            prompt_path,
            &identity,
            prompt,
            &unchecked,
            &current,
            &goal_binding,
        ),
    )
}

pub(super) fn binding_text(
    repo: &Path,
    prompt_path: &Path,
    identity: &BindingIdentity,
    prompt: &str,
    unchecked: &[String],
    current: &str,
    goal_binding: &GoalBindingResult,
) -> String {
    let checked = checked_projection(prompt);
    let scope = match resolve_log_dir_override(repo, Some(prompt_path), None) {
        Ok(Some(path)) => path.to_string_lossy().to_string(),
        Ok(None) => "not-run".to_string(),
        Err(error) => format!("refused: {error}"),
    };
    let failed_predicates = goal_binding.failed_predicates();
    let failed_predicates = if failed_predicates.is_empty() {
        "none".to_string()
    } else {
        failed_predicates.join(",")
    };
    let plan_scope = prompt_path
        .file_name()
        .and_then(|x| x.to_str())
        .and_then(|x| x.strip_suffix(".prompt.md"))
        .unwrap_or("unknown");
    let coordinator = repo
        .join(".dev/pipeline")
        .join(plan_scope)
        .join("coordinator.json");
    let guarded = std::fs::read(&coordinator)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CoordinatorState>(&bytes).ok())
        .is_some_and(|state| {
            state
                .activation_digest
                .as_ref()
                .is_some_and(|digest| !digest.trim().is_empty())
        });
    let coordinator_fields = if guarded {
        format!(
            "plan_scope: {plan_scope}\ncoordinator_path: {}\n",
            std::fs::canonicalize(&coordinator)
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default()
        )
    } else {
        String::new()
    };
    format!(
        "binding_scope: {}\n{}execution_digest: {}\nexecution_binding_sha256: {}\nprompt_path: {}\nprompt_sha256: {}\nhead: {}\nchecked_tasks: {checked}\nunchecked_tasks: {}\ncurrent_task: {current}\nevidence_path: {scope}\nexecutable_path: {}\nexecutable_sha256: {}\ngoal_binding: {}\ngoal_binding_failed_predicates: {failed_predicates}",
        if guarded {
            format!("coordinator:{plan_scope}")
        } else {
            "standalone".to_string()
        },
        coordinator_fields,
        identity.execution_digest,
        identity.execution_binding_sha256,
        prompt_path.display(),
        identity.prompt_hash,
        identity.head,
        unchecked.join(","),
        identity.executable_path,
        identity.executable_sha256,
        if goal_binding.passed() {
            "pass"
        } else {
            "fail"
        }
    )
}

/// The AUDIT decision of the task that the receipt judges: the stop-at target,
/// else the active task, else the last checked task.
pub(super) fn handback_audit_line(
    prompt_path: &Path,
    prompt: &str,
    stop_at: Option<&str>,
) -> String {
    let checked = checked_task_ids(prompt);
    let unchecked = pipeline::receipt::task_checkbox_projection(prompt).unchecked;
    let target = stop_at
        .filter(|target| checked.contains(*target) || unchecked.iter().any(|id| id == target))
        .map(str::to_owned)
        .or_else(|| match current_task_value(prompt) {
            CurrentTaskValue::Active(active) => Some(active),
            _ => checked.iter().next_back().cloned(),
        });
    target.map_or_else(String::new, |task| {
        audit_requirement_line(&prompt_audit_requirement(prompt_path, prompt, &task))
    })
}
