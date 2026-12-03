//! The one resolver for a plan's integration branch.
//!
//! A plan declares the branch it lands on with an optional `## Status` line
//! `Integration Branch: <name>`. Without the line the branch is `main`. The
//! branch is never inferred from a git upstream or from the worktree origin.

use std::path::Path;
use std::process::Command;

/// Status field that declares the integration branch.
pub(crate) const FIELD: &str = "Integration Branch:";

/// Branch used when a plan does not declare one.
pub(crate) const DEFAULT_BRANCH: &str = "main";

/// A declared integration branch and its current tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegrationTarget {
    pub(crate) branch: String,
    pub(crate) tip: String,
}

/// The integration branch declared in the plan text, or `main` when absent.
pub(crate) fn declared(text: &str) -> Result<String, String> {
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
pub(crate) fn resolve(repo: &Path, text: &str) -> Result<IntegrationTarget, String> {
    let branch = declared(text)?;
    let tip = branch_tip(repo, &branch)?;
    Ok(IntegrationTarget { branch, tip })
}

/// The tip of an existing local branch with a valid name.
pub(crate) fn branch_tip(repo: &Path, branch: &str) -> Result<String, String> {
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
pub(crate) fn common_base(repo: &Path, branch: &str, head: &str) -> Option<String> {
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
pub(crate) fn protected_paths_base(repo: &Path, branch: &str) -> Result<String, String> {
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

        // A legacy plan resolves main, whose merge base is the first commit.
        let legacy = resolve(repo, "## Status\n\nCurrent Task: —\n").unwrap();
        assert_eq!(legacy.branch, "main");
        assert_ne!(
            common_base(repo, "main", &head).as_deref(),
            Some(integ_base.as_str())
        );

        assert!(resolve(repo, "## Status\n\nIntegration Branch: missing\n").is_err());
        assert!(resolve(repo, "## Status\n\nIntegration Branch: -x\n").is_err());

        // Finalizing on the integration branch itself uses refs/gal/last-good.
        run(repo, &["checkout", "-q", "integ"]);
        run(repo, &["update-ref", "refs/gal/last-good", &integ_base]);
        let tip = commit(repo, "on-integ");
        assert_eq!(
            common_base(repo, "integ", &tip).as_deref(),
            Some(integ_base.as_str())
        );
    }

    #[test]
    fn duplicate_field_fails() {
        let text = "## Status\n\nIntegration Branch: a\nIntegration Branch: b\n";
        assert!(declared(text).is_err());
    }
}
