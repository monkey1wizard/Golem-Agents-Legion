//! The pin that a passing preflight leaves in its receipt: the host, the dispatch mode and
//! the run identity that every later command of the run must agree with.

use super::plan_input::resolve_scope;
use pipeline::preflight_pin::{parse_pin_text, PinError, PreflightPin};
use pipeline::support::receipt_path::resolve_receipt_path;
use std::path::{Path, PathBuf};

pub(crate) fn read_pin(prompt: &Path) -> Result<PreflightPin, PinError> {
    let path = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|_| PinError::Unparseable)?;
    let text = std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            PinError::Missing
        } else {
            PinError::Unparseable
        }
    })?;
    parse_pin_text(&text)
}

pub(in crate::commands) fn workdir_preflight_receipt(
    workdir: &Path,
    prompt_path: &Path,
) -> Result<PathBuf, String> {
    resolve_receipt_path(Some(prompt_path), None, "preflight.receipt.md")
        .map(|relative| workdir.join(relative))
}

pub(in crate::commands) fn read_preflight_pin(
    workdir: &Path,
    prompt_path: &Path,
) -> Result<PreflightPin, PinError> {
    // read_pin resolves the canonical receipt relative to the process cwd. Keep that
    // fast path for the usual invocation and resolve against --workdir when the caller
    // dispatches from another directory.
    if std::env::current_dir().ok().as_deref() == Some(workdir) {
        return read_pin(prompt_path);
    }
    let receipt =
        workdir_preflight_receipt(workdir, prompt_path).map_err(|_| PinError::Unparseable)?;
    let text = std::fs::read_to_string(receipt).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PinError::Missing
        } else {
            PinError::Unparseable
        }
    })?;
    parse_pin_text(&text)
}

/// Runs that immutable binding records tie to the fixed namespace of the plan.
pub(in crate::commands) fn bound_pinned_runs(
    workdir: &Path,
    prompt: &Path,
) -> Result<Vec<String>, String> {
    let canonical_workdir = std::fs::canonicalize(workdir).map_err(|error| error.to_string())?;
    let worktree = pipeline::support::worktree_root::resolve_worktree_root(&canonical_workdir);
    let prompt_path = if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        worktree.join(prompt)
    };
    let prompt_path = std::fs::canonicalize(&prompt_path).map_err(|error| error.to_string())?;
    let common_dir =
        pipeline::support::git_dir::git_common_dir_in(&worktree).map_err(|e| e.to_string())?;
    let fixed =
        crate::commands::usage_capture::plan_evidence_run_id(&common_dir, &worktree, &prompt_path);
    let store =
        pipeline::report::EvidenceStore::open(&common_dir).map_err(|error| error.to_string())?;
    crate::commands::usage_capture::read_pin_bindings(
        &store,
        &fixed,
        &crate::commands::usage_capture::evidence_path_text(&worktree),
        &crate::commands::usage_capture::evidence_path_text(&prompt_path),
        &resolve_scope(&prompt_path)?,
    )
}

pub(crate) fn default_receipt_path(prompt: &Path) -> Result<PathBuf, String> {
    resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|error| format!("receipt scope resolution: {error}"))
}
