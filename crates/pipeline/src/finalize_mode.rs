//! The finalize-mode decision: whether a finalize run stands on a feature worktree or on the main
//! line. It is a pure function of the git observations, which the caller reads.

use crate::receipt::{CheckOutcome, CheckState};
use std::path::{Path, PathBuf};

/// One git query: `Ok` holds trimmed stdout (possibly empty), `Err` holds the
/// command line of the query that failed to run or exited non-zero.
pub type GitQuery = Result<String, String>;

/// Git observations that finalize-mode decides from.
pub struct FinalizeModeObservations {
    /// `git branch --show-current`; empty on a detached HEAD.
    pub branch: GitQuery,
    /// `git rev-parse --show-prefix`; empty at the repository root.
    pub show_prefix: GitQuery,
    /// `git rev-parse --path-format=absolute --git-dir --git-common-dir`; two lines.
    pub dirs: GitQuery,
    /// `git rev-parse HEAD`.
    pub head: GitQuery,
    /// Commit of `refs/heads/main`.
    pub main_tip: GitQuery,
    /// Commit of `refs/heads/master`.
    pub master_tip: GitQuery,
}

/// What the caller saw of Jujutsu. A repository without `.jj` has both fields false, and the
/// decision is then the git decision, unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JjObservations {
    /// A `.jj` directory sits at the repository root.
    pub root: bool,
}

const BRANCH_COMMAND: &str = "git branch --show-current";
const SHOW_PREFIX_COMMAND: &str = "git rev-parse --show-prefix";
const DIRS_COMMAND: &str = "git rev-parse --path-format=absolute --git-dir --git-common-dir";
const HEAD_COMMAND: &str = "git rev-parse HEAD";

fn mode_outcome(command: &str, state: CheckState, summary: impl Into<String>) -> CheckOutcome {
    CheckOutcome {
        name: "finalize-mode".to_string(),
        command: Some(command.to_string()),
        state,
        summary: summary.into(),
    }
}

fn mode_fail(command: &str, summary: impl Into<String>) -> CheckOutcome {
    mode_outcome(command, CheckState::Fail, summary)
}

pub fn mode_query_failed(command: &str) -> CheckOutcome {
    mode_fail(command, "cannot determine finalize mode: git query failed")
}

/// A failed branch query. In a jj workspace that has no commit yet, git HEAD is unborn and the query
/// fails, so with a `.jj` the message names that state. Without a `.jj` the generic text stays.
pub fn mode_query_failed_with_jj(command: &str, jj: &JjObservations) -> CheckOutcome {
    if jj.root && command == BRANCH_COMMAND {
        return mode_fail(
            command,
            "cannot determine finalize mode: this jj workspace has no git HEAD yet; run `jj commit` or `jj new` in the workspace, then rerun",
        );
    }
    mode_query_failed(command)
}

pub fn named_branch_outcome(branch: &str) -> CheckOutcome {
    let summary = if branch == "main" || branch == "master" {
        "already-on-main"
    } else {
        "worktree"
    };
    mode_outcome(BRANCH_COMMAND, CheckState::Pass, summary)
}

/// check(f): finalize-mode. A pure function of the observations.
///
/// Decision order:
/// 1. A query failure fails, and `command` names that query.
/// 2. A non-empty branch name decides alone: `main` or `master` gives
///    `already-on-main`, any other name gives `worktree`.
/// 3. A detached HEAD must sit at the repository root, else it fails.
/// 4. A git-dir that differs from the common git-dir gives `worktree (detached HEAD)`.
/// 5. A detached HEAD in the main working tree passes as `already-on-main`
///    when HEAD equals the tip of `main` or `master`, else it fails.
pub fn check_finalize_mode_from(obs: &FinalizeModeObservations) -> CheckOutcome {
    check_finalize_mode_with_jj(obs, &JjObservations::default())
}

/// [`check_finalize_mode_from`] with the Jujutsu observations. Only step 5 differs, and only with
/// a `.jj` at the root. A detached HEAD in the main working tree that is not at the tip of `main`
/// or `master` is a jj default workspace with commits that main does not have. It fails, because
/// a `worktree` label would send the main working tree into the finalize teardown. The message
/// names the jj state and the two ways out.
pub fn check_finalize_mode_with_jj(
    obs: &FinalizeModeObservations,
    jj: &JjObservations,
) -> CheckOutcome {
    let branch = match &obs.branch {
        Ok(branch) => branch,
        Err(command) => return mode_query_failed(command),
    };
    if !branch.is_empty() {
        return named_branch_outcome(branch);
    }

    let prefix = match &obs.show_prefix {
        Ok(prefix) => prefix,
        Err(command) => return mode_query_failed(command),
    };
    if !prefix.is_empty() {
        return mode_fail(
            SHOW_PREFIX_COMMAND,
            format!(
                "detached HEAD outside the repository root (prefix {prefix}); run from the root"
            ),
        );
    }

    let dirs = match &obs.dirs {
        Ok(dirs) => dirs,
        Err(command) => return mode_query_failed(command),
    };
    let mut lines = dirs.lines();
    let (Some(git_dir), Some(common_dir), None) = (lines.next(), lines.next(), lines.next()) else {
        return mode_fail(
            DIRS_COMMAND,
            "cannot determine finalize mode: git-dir output is not two paths",
        );
    };
    if git_dir != common_dir {
        return mode_outcome(DIRS_COMMAND, CheckState::Pass, "worktree (detached HEAD)");
    }

    let head = match &obs.head {
        Ok(head) => head,
        Err(command) => return mode_query_failed(command),
    };
    for tip in [&obs.main_tip, &obs.master_tip].into_iter().flatten() {
        if tip == head {
            return mode_outcome(HEAD_COMMAND, CheckState::Pass, "already-on-main");
        }
    }
    if jj.root && (obs.main_tip.is_ok() || obs.master_tip.is_ok()) {
        return mode_fail(
            HEAD_COMMAND,
            "this is a jj default workspace with commits that main does not have; run the work in a jj workspace under .dev/worktree, or move main to the commit and finalize as already-on-main",
        );
    }
    match (&obs.main_tip, &obs.master_tip) {
        (Err(command), Err(_)) => mode_fail(
            command,
            "detached HEAD in the main working tree, and neither refs/heads/main nor refs/heads/master exists",
        ),
        _ => mode_fail(
            HEAD_COMMAND,
            "detached HEAD in the main working tree is not at the tip of main or master",
        ),
    }
}

/// Resolve the prompt path `check_finalize_review_shape` reads when
/// `target` already ends in `.prompt.md` it is read as-is, otherwise its
/// sibling `<stem>.prompt.md` in the same directory is read instead (Sequence
/// 5 may pass either the source plan or the execution prompt).
pub fn resolve_finalize_review_prompt_path(target: &Path) -> PathBuf {
    let is_prompt = target
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.ends_with(".prompt.md"))
        .unwrap_or(false);
    if is_prompt {
        return target.to_path_buf();
    }
    let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let dir = target.parent().unwrap_or_else(|| Path::new(""));
    dir.join(format!("{stem}.prompt.md"))
}

/// Extract the body lines of a `## <heading>` (exact-match) section, bounded
/// by the next `## ` heading or end of file. Sibling of
/// `finalize_hygiene::section_body`, kept local because that one is private
/// to its own module.
pub fn review_section_body<'a>(lines: &'a [&'a str], heading: &str) -> Option<&'a [&'a str]> {
    let idx = lines.iter().position(|l| l.trim() == heading)?;
    let start = idx + 1;
    let end = lines[start..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map(|off| start + off)
        .unwrap_or(lines.len());
    Some(&lines[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Observations of a detached HEAD at the main working tree, with `main` at HEAD.
    fn mode_obs_detached_main_tree() -> FinalizeModeObservations {
        FinalizeModeObservations {
            branch: Ok(String::new()),
            show_prefix: Ok(String::new()),
            dirs: Ok("/repo/.git\n/repo/.git".to_string()),
            head: Ok("aaa".to_string()),
            main_tip: Ok("aaa".to_string()),
            master_tip: Err("git rev-parse --verify --quiet refs/heads/master^{commit}".to_string()),
        }
    }

    fn mode_obs_with_branch(branch: &str) -> FinalizeModeObservations {
        FinalizeModeObservations {
            branch: Ok(branch.to_string()),
            show_prefix: Err("git rev-parse --show-prefix".to_string()),
            dirs: Err(
                "git rev-parse --path-format=absolute --git-dir --git-common-dir".to_string(),
            ),
            head: Err("git rev-parse HEAD".to_string()),
            main_tip: Err("git rev-parse --verify --quiet refs/heads/main^{commit}".to_string()),
            master_tip: Err("git rev-parse --verify --quiet refs/heads/master^{commit}".to_string()),
        }
    }

    #[test]
    fn mode_detect_feature_branch_reports_worktree() {
        let out = check_finalize_mode_from(&mode_obs_with_branch("feature-branch"));
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "worktree");
    }

    #[test]
    fn mode_detect_main_reports_already_on_main() {
        let out = check_finalize_mode_from(&mode_obs_with_branch("main"));
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "already-on-main");
    }

    #[test]
    fn mode_detect_named_branch_decides_alone() {
        for branch in ["main", "master", "feat-foo", "fix/bar"] {
            let out = check_finalize_mode_from(&mode_obs_with_branch(branch));
            assert_eq!(out.state, CheckState::Pass, "branch {branch:?} must pass");
            assert_eq!(out.command.as_deref(), Some("git branch --show-current"));
        }
    }

    #[test]
    fn mode_detect_detached_linked_worktree_is_pass() {
        let mut obs = mode_obs_detached_main_tree();
        obs.dirs = Ok("/repo/.git/worktrees/w\n/repo/.git".to_string());
        obs.head = Ok("bbb".to_string());
        let out = check_finalize_mode_from(&obs);
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "worktree (detached HEAD)");
    }

    #[test]
    fn mode_detect_detached_main_tree_at_main_is_pass() {
        let out = check_finalize_mode_from(&mode_obs_detached_main_tree());
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "already-on-main");
    }

    #[test]
    fn mode_detect_detached_main_tree_at_master_is_pass() {
        let mut obs = mode_obs_detached_main_tree();
        obs.main_tip = Ok("bbb".to_string());
        obs.master_tip = Ok("aaa".to_string());
        let out = check_finalize_mode_from(&obs);
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "already-on-main");
    }

    #[test]
    fn mode_detect_detached_head_elsewhere_is_fail() {
        let mut obs = mode_obs_detached_main_tree();
        obs.head = Ok("ccc".to_string());
        let out = check_finalize_mode_from(&obs);
        assert_eq!(out.state, CheckState::Fail);
        assert!(out.summary.contains("not at the tip of main or master"));
        assert_eq!(out.command.as_deref(), Some("git rev-parse HEAD"));
    }

    #[test]
    fn mode_detect_a_jj_default_workspace_ahead_of_main_is_refused() {
        let mut obs = mode_obs_detached_main_tree();
        obs.head = Ok("ccc".to_string());
        let out = check_finalize_mode_with_jj(&obs, &JjObservations { root: true });
        assert_eq!(out.state, CheckState::Fail);
        assert!(
            out.summary
                .contains("jj default workspace with commits that main does not have"),
            "{}",
            out.summary
        );
        assert!(
            out.summary.contains("finalize as already-on-main"),
            "{}",
            out.summary
        );
    }

    #[test]
    fn mode_detect_a_jj_refusal_names_the_workspace_way_out() {
        let mut obs = mode_obs_detached_main_tree();
        obs.head = Ok("ccc".to_string());
        let out = check_finalize_mode_with_jj(&obs, &JjObservations { root: true });
        assert_eq!(out.state, CheckState::Fail);
        assert!(
            out.summary.contains("jj workspace under .dev/worktree"),
            "{}",
            out.summary
        );
    }

    #[test]
    fn mode_detect_jj_at_the_tip_of_main_is_still_already_on_main() {
        let obs = mode_obs_detached_main_tree();
        let jj = JjObservations { root: true };
        assert_eq!(
            check_finalize_mode_with_jj(&obs, &jj).summary,
            "already-on-main"
        );
    }

    #[test]
    fn mode_detect_without_jj_a_detached_head_ahead_of_main_keeps_the_git_message() {
        let mut obs = mode_obs_detached_main_tree();
        obs.head = Ok("ccc".to_string());
        let ancestor_but_no_jj = JjObservations { root: false };
        let out = check_finalize_mode_with_jj(&obs, &ancestor_but_no_jj);
        assert_eq!(out.state, CheckState::Fail);
        assert!(
            out.summary.contains("not at the tip of main or master"),
            "{}",
            out.summary
        );
        let git_only = check_finalize_mode_from(&obs);
        assert_eq!((out.state, out.summary), (git_only.state, git_only.summary));
    }

    #[test]
    fn mode_detect_a_failed_branch_query_names_a_jj_workspace_only_with_jj() {
        let command = "git branch --show-current";
        let jj = JjObservations { root: true };
        let with_jj = mode_query_failed_with_jj(command, &jj);
        assert_eq!(with_jj.state, CheckState::Fail);
        assert_eq!(with_jj.command.as_deref(), Some(command));
        assert!(
            with_jj.summary.contains("jj workspace has no git HEAD yet"),
            "{}",
            with_jj.summary
        );
        let without = mode_query_failed_with_jj(command, &JjObservations::default());
        assert_eq!(without.summary, mode_query_failed(command).summary);
        let other = mode_query_failed_with_jj("git rev-parse HEAD", &jj);
        assert_eq!(
            other.summary,
            mode_query_failed("git rev-parse HEAD").summary
        );
    }

    #[test]
    fn mode_detect_neither_branch_exists_is_fail() {
        let mut obs = mode_obs_detached_main_tree();
        obs.main_tip = Err("git rev-parse --verify --quiet refs/heads/main^{commit}".to_string());
        let out = check_finalize_mode_from(&obs);
        assert_eq!(out.state, CheckState::Fail);
        assert!(out
            .summary
            .contains("neither refs/heads/main nor refs/heads/master"));
        assert_eq!(
            out.command.as_deref(),
            Some("git rev-parse --verify --quiet refs/heads/main^{commit}")
        );
    }

    #[test]
    fn mode_detect_subdirectory_detached_is_fail() {
        let mut obs = mode_obs_detached_main_tree();
        obs.show_prefix = Ok("crates/cli/".to_string());
        let out = check_finalize_mode_from(&obs);
        assert_eq!(out.state, CheckState::Fail);
        assert_eq!(out.command.as_deref(), Some("git rev-parse --show-prefix"));
    }

    #[test]
    fn mode_detect_query_failures_are_fail_and_name_the_command() {
        let cases: [(fn(&mut FinalizeModeObservations), &str); 4] = [
            (
                |o| o.branch = Err("git branch --show-current".to_string()),
                "git branch --show-current",
            ),
            (
                |o| o.show_prefix = Err("git rev-parse --show-prefix".to_string()),
                "git rev-parse --show-prefix",
            ),
            (
                |o| {
                    o.dirs = Err(
                        "git rev-parse --path-format=absolute --git-dir --git-common-dir"
                            .to_string(),
                    )
                },
                "git rev-parse --path-format=absolute --git-dir --git-common-dir",
            ),
            (
                |o| o.head = Err("git rev-parse HEAD".to_string()),
                "git rev-parse HEAD",
            ),
        ];
        for (break_query, expected) in cases {
            let mut obs = mode_obs_detached_main_tree();
            break_query(&mut obs);
            let out = check_finalize_mode_from(&obs);
            assert_eq!(out.state, CheckState::Fail, "expected fail for {expected}");
            assert_eq!(out.command.as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_source_plan_resolves_to_its_sibling_prompt_and_a_prompt_stays() {
        assert_eq!(
            resolve_finalize_review_prompt_path(Path::new(".dev/plans/a.md")),
            PathBuf::from(".dev/plans/a.prompt.md")
        );
        assert_eq!(
            resolve_finalize_review_prompt_path(Path::new(".dev/plans/a.prompt.md")),
            PathBuf::from(".dev/plans/a.prompt.md")
        );
    }

    #[test]
    fn a_review_section_body_ends_at_the_next_level_two_heading() {
        let lines = [
            "# Title",
            "## Requirements",
            "one",
            "two",
            "## Next",
            "three",
        ];
        assert_eq!(
            review_section_body(&lines, "## Requirements"),
            Some(&lines[2..4])
        );
        assert_eq!(review_section_body(&lines, "## Missing"), None);
    }
}
