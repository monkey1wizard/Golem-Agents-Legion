//! The audit a task must pass before it closes: which prompt rows require one and which commits it covers.

use super::prompt_status::{check_task_commit, task_final_commit};
use pipeline::prompt_status::{current_task_value, CurrentTaskValue};
use pipeline::receipt::CheckState;
use std::path::Path;

/// Whether one task owes AUDIT evidence. Protected Paths are read at the base
/// commits of the task, and a cause that prevents a read requires AUDIT.
pub(crate) fn audit_requirement_for(
    repo: &Path,
    prompt_text: &str,
    task: &str,
) -> pipeline::task_spec::AuditRequirement {
    let protected = audit_base_commits(repo, prompt_text, task).and_then(|bases| {
        let mut entries = Vec::new();
        for base in bases {
            for entry in crate::commands::support::protected_paths::protected_paths_at(repo, &base)?
            {
                if !entries.contains(&entry) {
                    entries.push(entry);
                }
            }
        }
        Ok(entries)
    });
    pipeline::task_spec::audit_requirement(
        prompt_text,
        task,
        protected.as_deref().map_err(|cause| cause.as_str()),
    )
}

/// The full SHA of each commit whose Protected Paths bind a task. The active task records the
/// commit it started from in `Status`. A closed task has no such record, so it takes the first
/// parent of its commit note. Both also take the base of the integration branch, which no commit
/// of the plan precedes, so an entry that the plan removed still counts. The decision is the same
/// before and after the task closes.
fn audit_base_commits(repo: &Path, prompt_text: &str, task: &str) -> Result<Vec<String>, String> {
    let active = matches!(
        current_task_value(prompt_text),
        CurrentTaskValue::Active(current) if current == task
    );
    let resolve = |revision: String| {
        crate::commands::support::git::run_git(
            repo,
            &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        )
        .map(|resolved| String::from_utf8_lossy(&resolved).trim().to_owned())
        .map_err(|error| format!("cannot resolve the base commit {revision}: {error}"))
    };
    let primary = if active {
        let revision = prompt_text
            .lines()
            .skip_while(|line| line.trim_end() != "## Status")
            .skip(1)
            .take_while(|line| !line.starts_with("## "))
            .find_map(|line| line.trim().strip_prefix("Task Base Commit:"))
            .map(str::trim)
            .filter(|value| {
                (7..=64).contains(&value.len())
                    && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or("Status has no readable Task Base Commit")?
            .to_owned();
        resolve(revision)?
    } else {
        let note = check_task_commit(task, prompt_text, repo);
        if note.state != CheckState::Pass {
            return Err(note.summary);
        }
        let hash = task_final_commit(prompt_text, task)
            .ok_or_else(|| format!("{task} has no commit note"))?;
        resolve(format!("{hash}^1"))?
    };
    let branch = pipeline::support::integration_branch::declared(prompt_text)?;
    let common = pipeline::support::integration_branch::protected_paths_base(repo, &branch)?;
    Ok(vec![primary, common])
}

/// The AUDIT decision for the repository that holds the prompt in `.dev/plans/`.
pub(crate) fn prompt_audit_requirement(
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
) -> pipeline::task_spec::AuditRequirement {
    match prompt_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        Some(repo) if repo.as_os_str().is_empty() => {
            audit_requirement_for(Path::new("."), prompt_text, task)
        }
        Some(repo) => audit_requirement_for(repo, prompt_text, task),
        None => pipeline::task_spec::audit_requirement(
            prompt_text,
            task,
            Err("the prompt path names no repository root"),
        ),
    }
}

/// The receipt line that records one AUDIT decision.
pub(crate) fn audit_requirement_line(decision: &pipeline::task_spec::AuditRequirement) -> String {
    format!(
        "audit_requirement: required={} reason={}\n",
        decision.required,
        decision.reason.replace(['\r', '\n'], " ")
    )
}
