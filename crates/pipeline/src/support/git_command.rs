//! How command handlers start `git` and read what it prints. Each handler keeps its own error
//! text and its own choice between strict and lossy decoding. These functions hold only the
//! parts that are the same everywhere.
//!
//! Two ways to name the directory exist because they differ for a relative path: `-C` is
//! resolved by git, and the working directory is resolved by the operating system.

use std::io;
use std::path::Path;
use std::process::{Command, Output};

/// A `git` command whose working directory is `dir`.
pub fn build_git_in(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir);
    command
}

/// A `git` command that receives `dir` through `-C` and keeps the working directory of this
/// process.
pub fn build_git_at(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    command
}

/// Runs `git` with `args` and the working directory `dir`. The error is a failure to start
/// the process. An exit status that reports failure is still `Ok`.
pub fn run_git_in(dir: &Path, args: &[&str]) -> io::Result<Output> {
    build_git_in(dir).args(args).output()
}

/// Runs `git -C <dir>` with `args`. The error is a failure to start the process. An exit
/// status that reports failure is still `Ok`.
pub fn run_git_at(dir: &Path, args: &[&str]) -> io::Result<Output> {
    build_git_at(dir).args(args).output()
}

/// The output of a process that started and exited with success, otherwise `None`.
pub fn keep_successful(result: io::Result<Output>) -> Option<Output> {
    result.ok().filter(|output| output.status.success())
}

/// The standard output as text without surrounding whitespace. Bytes that are not UTF-8 are
/// replaced.
pub fn trim_stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The standard error as text without surrounding whitespace. Bytes that are not UTF-8 are
/// replaced.
pub fn trim_stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// The trimmed standard output of a process that exited with success and printed something,
/// otherwise `None`.
pub fn read_nonempty_stdout(result: io::Result<Output>) -> Option<String> {
    keep_successful(result)
        .map(|output| trim_stdout(&output))
        .filter(|text| !text.is_empty())
}

/// The message for a `git` call that exited with failure: the arguments, then what git wrote
/// to standard error.
pub fn describe_git_failure(args: &[&str], output: &Output) -> String {
    format!("git {} failed: {}", args.join(" "), trim_stderr(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABSENT_REF: &[&str] = &["rev-parse", "--verify", "refs/heads/absent-branch"];

    fn init_repo() -> tempfile::TempDir {
        let temp = tempfile::TempDir::new().unwrap();
        let output = run_git_in(temp.path(), &["init", "--quiet"]).unwrap();
        assert!(output.status.success(), "{}", trim_stderr(&output));
        temp
    }

    #[test]
    fn both_directory_forms_run_git_in_the_named_repository() {
        let repo = init_repo();
        let inside = &["rev-parse", "--is-inside-work-tree"];
        let in_dir = run_git_in(repo.path(), inside).unwrap();
        let at_dir = run_git_at(repo.path(), inside).unwrap();
        assert_eq!(trim_stdout(&in_dir), "true");
        assert_eq!(trim_stdout(&at_dir), "true");
        assert!(in_dir.stdout.ends_with(b"\n"), "the raw output stays whole");
    }

    #[test]
    fn a_failed_exit_is_an_output_and_not_an_error() {
        let repo = init_repo();
        let output = run_git_at(repo.path(), ABSENT_REF).unwrap();
        assert!(!output.status.success());
        assert!(keep_successful(Ok(output)).is_none());
    }

    #[test]
    fn keep_successful_drops_a_process_that_did_not_start() {
        let failed = Err(io::Error::other("no such program"));
        assert!(keep_successful(failed).is_none());
        let repo = init_repo();
        let kept = keep_successful(run_git_in(repo.path(), &["rev-parse", "--git-dir"]));
        assert_eq!(
            kept.map(|output| trim_stdout(&output)).as_deref(),
            Some(".git")
        );
    }

    #[test]
    fn read_nonempty_stdout_needs_success_and_text() {
        let repo = init_repo();
        let printed = read_nonempty_stdout(run_git_in(repo.path(), &["rev-parse", "--git-dir"]));
        assert_eq!(printed.as_deref(), Some(".git"));
        // This call exits with success and prints nothing, because a new repository has no tag.
        let silent = read_nonempty_stdout(run_git_in(repo.path(), &["tag", "--list"]));
        assert_eq!(silent, None);
        assert_eq!(
            read_nonempty_stdout(run_git_in(repo.path(), ABSENT_REF)),
            None
        );
        assert_eq!(
            read_nonempty_stdout(Err(io::Error::other("no start"))),
            None
        );
    }

    #[test]
    fn describe_git_failure_names_the_arguments_and_the_trimmed_stderr() {
        let repo = init_repo();
        let output = run_git_in(repo.path(), ABSENT_REF).unwrap();
        let stderr = trim_stderr(&output);
        assert!(!stderr.is_empty());
        assert_eq!(stderr, stderr.trim());
        assert_eq!(
            describe_git_failure(ABSENT_REF, &output),
            format!("git rev-parse --verify refs/heads/absent-branch failed: {stderr}")
        );
    }
}
