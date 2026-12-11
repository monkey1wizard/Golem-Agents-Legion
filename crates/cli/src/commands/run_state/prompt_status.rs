//! What the execution prompt records about the run: the `Current Task` cursor of its
//! `Status` section, and the commit that decides the evidence of a task.

use pipeline::receipt::{CheckOutcome, CheckState};
use pipeline::task_spec::commit_note_hash;
use std::path::Path;

/// The commit whose tree decides the TEST evidence of a task: the commit note of its checked
/// bullet, or the `Task Final Commit` of the `Status` section while the task is still open.
pub(in crate::commands) fn consumer_final_commit(text: &str, task: &str) -> Option<String> {
    task_final_commit(text, task).or_else(|| status_value(text, "Task Final Commit:"))
}

/// The value of a `Status` field of the prompt. The scan holds to the `## Status` section.
pub(crate) fn status_value(text: &str, field: &str) -> Option<String> {
    text.lines()
        .skip_while(|line| line.trim_end() != "## Status")
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .find_map(|line| line.trim().strip_prefix(field))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) fn task_final_commit(prompt_text: &str, task: &str) -> Option<String> {
    prompt_text.lines().find_map(|line| {
        pipeline::task_spec::parse_plan_task_bullet(line)
            .filter(|parsed| parsed.checked && parsed.id == task)
            .and_then(|_| commit_note_hash(line))
    })
}

pub(crate) fn resolve_git_commit(repo: &Path, rev: &str) -> Option<String> {
    let revision = format!("{rev}^{{commit}}");
    crate::commands::support::git::read_nonempty_stdout(crate::commands::support::git::run_git_in(
        repo,
        &["rev-parse", "--verify", &revision],
    ))
}

/// The pure part of the committed-task witness for a host `no-writeback` attempt. The attempt
/// kept `HEAD` unmoved between open and close, so it never committed its own edits, and the
/// task is committed as [`committed_task_preconditions`] requires. Returns the task final
/// commit and the current `HEAD`. Converge-check, the accepted-evidence reader, and the
/// implementation recovery all decide through this one function.
pub(crate) fn committed_no_writeback_witness(
    repo: &Path,
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
    open_head: Option<&str>,
    close_head: Option<&str>,
) -> Option<(String, String)> {
    if !dispatch::host_attempt_state::attempt_head_unmoved(open_head, close_head) {
        return None;
    }
    committed_task_preconditions(repo, prompt_path, prompt_text, task)
}

/// Verify that `task` is checked with a commit note that is an ancestor of `HEAD`
/// and that the worktree has no changes outside `.dev/pipeline/` and `prompt_path`.
pub(crate) fn committed_task_preconditions(
    repo: &Path,
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
) -> Option<(String, String)> {
    let note = task_final_commit(prompt_text, task)?;
    let final_sha = resolve_git_commit(repo, &note)?;
    let head_sha = resolve_git_commit(repo, "HEAD")?;
    let is_ancestor = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &final_sha, &head_sha])
        .current_dir(repo)
        .status()
        .is_ok_and(|status| status.success());
    if !is_ancestor {
        return None;
    }
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(repo)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let prompt_relative = repo
        .canonicalize()
        .ok()
        .zip(prompt_path.canonicalize().ok())
        .and_then(|(root, prompt)| prompt.strip_prefix(root).ok().map(Path::to_path_buf))
        .or_else(|| prompt_path.strip_prefix(repo).ok().map(Path::to_path_buf))
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    let is_excluded = |raw_path: &str| -> bool {
        let normalized = raw_path.trim().trim_matches('"').replace('\\', "/");
        normalized.starts_with(".dev/pipeline/")
            || prompt_relative.as_deref() == Some(normalized.as_str())
    };
    let dirty = String::from_utf8_lossy(&status.stdout).lines().any(|line| {
        let Some(rest) = line.get(3..) else {
            return true;
        };
        if let Some((from, to)) = rest.split_once(" -> ") {
            !is_excluded(from) || !is_excluded(to)
        } else {
            !is_excluded(rest)
        }
    });
    if dirty {
        return None;
    }
    Some((final_sha, head_sha))
}

/// check(b): the T-NN task line's `*(hash)*` commit note must resolve to a real commit.
///
/// `pub(crate)`: reused by `finalize_check`'s check(g) for per-task commit validation.
pub(crate) fn check_task_commit(task: &str, prompt_text: &str, repo_root: &Path) -> CheckOutcome {
    let name = "task-commit-existence".to_string();
    let task_line = prompt_text.lines().find(|line| {
        pipeline::task_spec::parse_plan_task_bullet(line)
            .is_some_and(|parsed| parsed.checked && parsed.id == task)
    });
    let Some(line) = task_line else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: format!("{} has no [x] task line in this prompt", task),
        };
    };
    let Some(hash) = commit_note_hash(line) else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: format!("{} task line carries no *(hash)* commit note", task),
        };
    };
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("cat-file")
        .arg("-e")
        .arg(format!("{hash}^{{commit}}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    CheckOutcome {
        name,
        command: Some(format!("git cat-file -e {hash}")),
        state: if ok {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if ok {
            format!("commit {hash} exists")
        } else {
            format!("commit {hash} not found")
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_task_takes_its_final_commit_from_the_status_section() {
        let prompt = "## Status\n\nTask Final Commit: abc1234\n\n## Tasks\n\n- [ ] TASK-A open\n";
        assert_eq!(
            consumer_final_commit(prompt, "TASK-A"),
            Some("abc1234".into())
        );
        assert_eq!(consumer_final_commit("## Tasks\n", "TASK-A"), None);
    }
}
