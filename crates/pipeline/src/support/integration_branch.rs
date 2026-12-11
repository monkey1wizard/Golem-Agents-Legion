//! The one resolver for a plan's integration branch.
//!
//! A plan declares the branch it lands on with an optional `## Status` line
//! `Integration Branch: <name>`. Without the line the branch is `main`. The
//! branch is never inferred from a git upstream or from the worktree origin.

use std::path::Path;
use std::process::Command;

/// Status field that declares the integration branch.
pub const FIELD: &str = "Integration Branch:";

/// Branch used when a plan does not declare one.
pub const DEFAULT_BRANCH: &str = "main";

/// A declared integration branch and its current tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationTarget {
    pub branch: String,
    pub tip: String,
}

/// The integration branch declared in the plan text, or `main` when absent.
pub fn declared(text: &str) -> Result<String, String> {
    let Some(status) = text
        .split_once("## Status")
        .and_then(|(_, rest)| rest.split("\n## ").next())
    else {
        return Ok(DEFAULT_BRANCH.into());
    };
    let values: Vec<&str> = status
        .lines()
        .filter_map(|line| line.trim().strip_prefix(FIELD).map(str::trim))
        .collect();
    match values.as_slice() {
        [] => Ok(DEFAULT_BRANCH.into()),
        [value] if value.is_empty() || *value == "—" || *value == "-" => {
            Ok(DEFAULT_BRANCH.into())
        }
        [value] => Ok((*value).to_owned()),
        _ => Err(format!("{FIELD} appears more than once in ## Status")),
    }
}

/// Resolve the declared branch to an existing local branch and its tip.
pub fn resolve(repo: &Path, text: &str) -> Result<IntegrationTarget, String> {
    let branch = declared(text)?;
    let tip = branch_tip(repo, &branch)?;
    Ok(IntegrationTarget { branch, tip })
}

/// The tip of an existing local branch with a valid name.
pub fn branch_tip(repo: &Path, branch: &str) -> Result<String, String> {
    if branch.starts_with('-')
        || git(repo, &["check-ref-format", "--branch", branch]).as_deref() != Some(branch)
    {
        return Err(format!("{FIELD} {branch:?} is not a valid branch name"));
    }
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )
    .ok_or_else(|| format!("{FIELD} {branch:?} is not an existing local branch"))
}

/// The fixed base a gate diffs against. Finalizing on the integration branch
/// itself uses `refs/gal/last-good`. Any other branch uses its merge base with
/// the integration branch.
pub fn common_base(repo: &Path, branch: &str, head: &str) -> Option<String> {
    let current = git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if current.as_deref() == Some(branch) {
        git(
            repo,
            &["rev-parse", "--verify", "refs/gal/last-good^{commit}"],
        )
    } else {
        git(repo, &["merge-base", &format!("refs/heads/{branch}"), head])
    }
}

/// The commit whose Protected Paths bind the tasks of a plan with the integration branch
/// `branch`. It is the merge base of the branch and HEAD, which no commit of the plan precedes.
/// When the merge base is HEAD itself, as on the integration branch or on a detached HEAD there,
/// it is `refs/gal/last-good`. A merge base or ref that cannot be resolved is an error.
pub fn protected_paths_base(repo: &Path, branch: &str) -> Result<String, String> {
    let head = git(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .ok_or("HEAD cannot be resolved to a commit")?;
    let base = git(
        repo,
        &["merge-base", &format!("refs/heads/{branch}"), &head],
    )
    .ok_or_else(|| format!("no merge base of HEAD and the integration branch {branch}"))?;
    if base != head {
        return Ok(base);
    }
    git(
        repo,
        &["rev-parse", "--verify", "refs/gal/last-good^{commit}"],
    )
    .ok_or_else(|| {
        format!("HEAD is the merge base with {branch} and refs/gal/last-good cannot be resolved")
    })
}

/// The base that a task diff starts from, and how it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOwnBase {
    /// The revision to diff from. It is the task base itself unless the integration branch was
    /// merged into the task.
    pub base: String,
    /// Empty when `base` is the task base and nothing needs saying. Otherwise it says how `base`
    /// was built, or why the task base was kept.
    pub reason: String,
}

/// The base of the task's own change. Let B be `task_base`, H `head`, I the tip of `branch` and X
/// the merge base of H and I. When X is an ancestor of B, or H itself, the task base stays B.
/// Otherwise the integration branch was merged into the task, and the base is a commit that
/// merges B with X, built by `git merge-tree --write-tree`. It touches no working tree and moves
/// no ref. A diff from it to H holds only the task's own commits. When git cannot build it, as
/// for a conflict, or no merge base exists, the base stays B and the reason says why. The
/// fallback only selects more, because B to H holds everything that the merge brought.
pub fn task_own_base(repo: &Path, branch: &str, task_base: &str, head: &str) -> TaskOwnBase {
    let keep = |why: String| TaskOwnBase {
        base: task_base.to_owned(),
        reason: format!("task base {task_base} kept: {why}"),
    };
    let Some(x) = git(repo, &["merge-base", &format!("refs/heads/{branch}"), head]) else {
        return keep(format!("no merge base of {head} and {branch}"));
    };
    let (Some(base_commit), Some(head_commit)) = (
        git(
            repo,
            &["rev-parse", "--verify", &format!("{task_base}^{{commit}}")],
        ),
        git(
            repo,
            &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
        ),
    ) else {
        return keep("the task base or head is not a commit".to_owned());
    };
    let is_ancestor = |older: &str, newer: &str| {
        Command::new("git")
            .current_dir(repo)
            .args(["merge-base", "--is-ancestor", older, newer])
            .output()
            .is_ok_and(|output| output.status.success())
    };
    if x == head_commit || is_ancestor(&x, &base_commit) {
        return TaskOwnBase {
            base: task_base.to_owned(),
            reason: String::new(),
        };
    }
    let merged = Command::new("git")
        .current_dir(repo)
        .args([
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &base_commit,
            &x,
        ])
        .output();
    let tree = match merged {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty()),
        Ok(output) if output.status.code() == Some(1) => {
            return keep(format!("merging {x} into it conflicts"));
        }
        Ok(output) => {
            return keep(format!(
                "git merge-tree failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(error) => return keep(format!("git merge-tree could not run: {error}")),
    };
    let Some(tree) = tree else {
        return keep("git merge-tree gave no tree".to_owned());
    };
    let commit = git(
        repo,
        &[
            "-c",
            "user.name=gal",
            "-c",
            "user.email=gal@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            &tree,
            "-p",
            &base_commit,
            "-p",
            &x,
            "-m",
            "gal task own base",
        ],
    );
    match commit {
        Some(commit) => TaskOwnBase {
            reason: format!(
                "task base {commit} is the task base {base_commit} merged with {x}, the merge base \
                 of the head and {branch}"
            ),
            base: commit,
        },
        None => keep("git commit-tree failed".to_owned()),
    }
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_plan_without_the_field_uses_main() {
        let text = "# Plan\n\n## Status\n\nTask Base Commit: —\n\n## Tasks\n";
        assert_eq!(declared(text).as_deref(), Ok("main"));
        assert_eq!(declared("no status").as_deref(), Ok("main"));
    }

    #[test]
    fn declared_field_names_the_branch() {
        let text = "## Status\n\nIntegration Branch: feat-gal-governance-metrics\n\n## Tasks\n\nIntegration Branch: ignored\n";
        assert_eq!(declared(text).as_deref(), Ok("feat-gal-governance-metrics"));
    }

    fn run(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(repo: &Path, file: &str) -> String {
        std::fs::write(repo.join(file), file).unwrap();
        run(repo, &["add", "-A"]);
        run(repo, &["commit", "-q", "-m", file]);
        run(repo, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_declared_branch_other_than_main_sets_the_base() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.email", "t@t"]);
        run(repo, &["config", "user.name", "t"]);
        run(repo, &["config", "commit.gpgsign", "false"]);
        commit(repo, "init");
        run(repo, &["checkout", "-q", "-b", "integ"]);
        let integ_base = commit(repo, "integ");
        run(repo, &["checkout", "-q", "-b", "feature"]);
        let head = commit(repo, "feature");
        run(repo, &["checkout", "-q", "main"]);
        commit(repo, "main-only");
        run(repo, &["checkout", "-q", "feature"]);

        let text = "## Status\n\nIntegration Branch: integ\n";
        let target = resolve(repo, text).unwrap();
        assert_eq!(target.branch, "integ");
        assert_eq!(target.tip, integ_base);
        assert_eq!(
            common_base(repo, "integ", &head).as_deref(),
            Some(integ_base.as_str())
        );

        // A legacy plan declares no branch, so it resolves main, and the base differs because
        // the merge base with main is the first commit.
        let legacy = resolve(repo, "## Status\n\nCurrent Task: —\n").unwrap();
        assert_eq!(legacy.branch, "main");
        assert_ne!(
            common_base(repo, "main", &head).as_deref(),
            Some(integ_base.as_str())
        );

        assert!(resolve(repo, "## Status\n\nIntegration Branch: missing\n").is_err());
        assert!(resolve(repo, "## Status\n\nIntegration Branch: -x\n").is_err());

        // On the integration branch itself the base is refs/gal/last-good, because HEAD is its
        // own merge base there.
        run(repo, &["checkout", "-q", "integ"]);
        run(repo, &["update-ref", "refs/gal/last-good", &integ_base]);
        let tip = commit(repo, "on-integ");
        assert_eq!(
            common_base(repo, "integ", &tip).as_deref(),
            Some(integ_base.as_str())
        );
    }

    fn own_base_repo() -> (tempfile::TempDir, String) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.email", "t@t"]);
        run(repo, &["config", "user.name", "t"]);
        run(repo, &["config", "commit.gpgsign", "false"]);
        commit(repo, "init");
        run(repo, &["checkout", "-q", "-b", "feature"]);
        let base = commit(repo, "task-base");
        (tmp, base)
    }

    fn own_files(repo: &Path, base: &str, head: &str) -> Vec<String> {
        run(repo, &["diff", "--name-only", base, head])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn task_own_base_without_a_merge_is_the_task_base() {
        let (tmp, base) = own_base_repo();
        let repo = tmp.path();
        commit(repo, "own-one");
        let head = commit(repo, "own-two");
        let own = task_own_base(repo, "main", &base, &head);
        assert_eq!(own.base, base);
        assert!(own.reason.is_empty(), "{own:?}");
    }

    #[test]
    fn task_own_base_after_a_main_merge_leaves_only_the_task_commits() {
        let (tmp, base) = own_base_repo();
        let repo = tmp.path();
        commit(repo, "own-one");
        run(repo, &["checkout", "-q", "main"]);
        commit(repo, "main-one");
        commit(repo, "main-two");
        run(repo, &["checkout", "-q", "feature"]);
        run(repo, &["merge", "-q", "--no-edit", "main"]);
        let head = commit(repo, "own-two");
        assert_eq!(
            own_files(repo, &base, &head),
            ["main-one", "main-two", "own-one", "own-two"]
        );
        let own = task_own_base(repo, "main", &base, &head);
        assert_ne!(own.base, base);
        assert_eq!(own_files(repo, &own.base, &head), ["own-one", "own-two"]);
        assert!(own.reason.contains(&own.base), "{own:?}");
        assert!(own.reason.contains(&base), "{own:?}");
    }

    #[test]
    fn task_own_base_with_a_conflicting_merge_keeps_the_task_base() {
        let (tmp, _base) = own_base_repo();
        let repo = tmp.path();
        std::fs::write(repo.join("shared"), "task\n").unwrap();
        run(repo, &["add", "-A"]);
        run(repo, &["commit", "-q", "-m", "task shared"]);
        run(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("shared"), "main\n").unwrap();
        run(repo, &["add", "-A"]);
        run(repo, &["commit", "-q", "-m", "main shared"]);
        run(repo, &["checkout", "-q", "feature"]);
        // The task base is before both edits, so merging main into it would not conflict. A
        // base that already holds the task's edit makes the merge conflict.
        let conflicting = run(repo, &["rev-parse", "HEAD"]);
        let _ = run(repo, &["merge", "-q", "--no-edit", "-X", "ours", "main"]);
        let head = commit(repo, "own-two");
        let own = task_own_base(repo, "main", &conflicting, &head);
        assert_eq!(own.base, conflicting);
        assert!(own.reason.contains("conflicts"), "{own:?}");
    }

    #[test]
    fn task_own_base_on_the_integration_branch_itself_is_the_task_base() {
        let (tmp, base) = own_base_repo();
        let repo = tmp.path();
        run(repo, &["checkout", "-q", "main"]);
        let head = commit(repo, "main-one");
        let own = task_own_base(repo, "main", &base, &head);
        assert_eq!(own.base, base);
    }

    #[test]
    fn duplicate_field_fails() {
        let text = "## Status\n\nIntegration Branch: a\nIntegration Branch: b\n";
        assert!(declared(text).is_err());
    }
}
