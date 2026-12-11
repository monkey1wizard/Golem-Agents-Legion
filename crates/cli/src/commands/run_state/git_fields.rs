//! The git fields that a task spec and an evidence record name for a run: the branch and the
//! commit, or `unknown` when git cannot answer.

use std::path::Path;

pub(in crate::commands) fn git_current_branch() -> String {
    git_capture(&["rev-parse", "--abbrev-ref", "HEAD"])
}

pub(in crate::commands) fn git_head_short() -> String {
    git_capture(&["rev-parse", "--short", "HEAD"])
}

pub(in crate::commands) fn git_head_full() -> String {
    git_capture(&["rev-parse", "HEAD"])
}

/// Capture trimmed stdout of a `git` invocation, falling back to `"unknown"` (the spec's
/// git fields are informational; `run_dispatch` re-derives the authoritative values for
/// the executor log).
pub(in crate::commands) fn git_capture(args: &[&str]) -> String {
    // The shared runners need a directory, and this call names none, because git must run
    // where this process runs.
    crate::commands::support::git::read_nonempty_stdout(
        std::process::Command::new("git").args(args).output(),
    )
    .unwrap_or_else(|| "unknown".to_string())
}

/// `git -C <workdir> <args>` stdout, trimmed, or `unknown`. The spec's git fields are
/// informational, but they must describe the workdir under review, not the process cwd.
pub(in crate::commands) fn git_capture_in(workdir: &Path, args: &[&str]) -> String {
    crate::commands::support::git::read_nonempty_stdout(crate::commands::support::git::run_git_at(
        workdir, args,
    ))
    .unwrap_or_else(|| "unknown".to_string())
}
