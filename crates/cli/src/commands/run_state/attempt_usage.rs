//! The usage and the account quota of one attempt, stored under the run that the preflight pin
//! names, or under a standalone run when no pin is readable.

use super::plan_input::plan_slug_from_path;
use super::preflight_pin::read_preflight_pin;
use dispatch::dispatch::DispatchQuota;
use pipeline::support::worktree_root::canonical_worktree_text;
use std::path::Path;

/// Captures the usage and the account quota of one pipeline attempt into its run's usage store.
///
/// The run identity comes from the preflight pin. When no pin is readable, the capture is
/// skipped and the reason is printed, so no conversation or run is chosen automatically.
/// The quota of the return is stored for the attempt, and its reference or reason is printed.
/// A capture failure is printed on stderr and never changes the attempt outcome.
pub(in crate::commands) fn capture_pipeline_usage(
    workdir: &Path,
    prompt_path: Option<&Path>,
    attempt_id: &str,
    log_path: Option<&Path>,
    quota: Option<&DispatchQuota>,
) {
    let Some(prompt_path) = prompt_path else {
        return;
    };
    let Some(plan_id) = plan_slug_from_path(prompt_path) else {
        eprintln!(
            "gal pipeline: usage not captured for attempt {attempt_id}: no plan id in the prompt path"
        );
        return;
    };
    let run_id = match read_preflight_pin(workdir, prompt_path) {
        Ok(pin) => pin.run_id,
        Err(_) => {
            eprintln!(
                "gal pipeline: usage not captured for attempt {attempt_id}: no preflight run identity"
            );
            return;
        }
    };
    capture_run_usage(workdir, &run_id, &plan_id, attempt_id, log_path, quota);
}

/// Plan scope of an attempt that has no preflight pin. No plan is named.
pub(in crate::commands) const STANDALONE_PLAN_SCOPE: &str = "standalone";

/// Captures the usage and quota of one attempt on a path that may have no preflight pin.
///
/// A preflight pin for the prompt names the run, and the attempt is captured as a pipeline attempt.
/// Without a pin, which includes a `None` prompt, the attempt is captured under its standalone run.
/// That run id is printed on stderr so `gal usage report --run` can read the rows. A capture failure
/// is printed and never changes the caller's exit code or receipts.
pub(in crate::commands) fn capture_attempt_usage(
    workdir: &Path,
    prompt_path: Option<&Path>,
    attempt_id: &str,
    log_path: Option<&Path>,
    quota: Option<&DispatchQuota>,
) {
    let pinned = prompt_path.is_some_and(|prompt| read_preflight_pin(workdir, prompt).is_ok());
    if pinned {
        capture_pipeline_usage(workdir, prompt_path, attempt_id, log_path, quota);
        return;
    }
    let run_id = format!("standalone-{attempt_id}");
    eprintln!("gal usage: standalone run {run_id} for attempt {attempt_id}");
    capture_run_usage(
        workdir,
        &run_id,
        STANDALONE_PLAN_SCOPE,
        attempt_id,
        log_path,
        quota,
    );
}

/// Captures the log of one attempt, and then its quota, into the usage store of `run_id`.
///
/// A `None` quota belongs to an attempt that read no account, so only the log is captured. A
/// failure is printed and never returned.
pub(in crate::commands) fn capture_run_usage(
    workdir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    log_path: Option<&Path>,
    quota: Option<&DispatchQuota>,
) {
    let common_dir = match pipeline::support::git_dir::git_common_dir_in(workdir) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("gal usage: usage not captured for attempt {attempt_id}: {message}");
            return;
        }
    };
    if let Err(error) = crate::commands::usage_capture::capture_logged_attempt(
        &common_dir,
        workdir,
        run_id,
        plan_id,
        attempt_id,
        log_path,
        None,
    ) {
        eprintln!("gal usage: usage capture failed for attempt {attempt_id}: {error}");
    }
    if let Some(quota) = quota {
        capture_attempt_quota(workdir, &common_dir, run_id, plan_id, attempt_id, quota);
    }
}

/// Stores the quota of one pipeline return and prints its reference or its reason.
///
/// A missing worktree or store prints the reason and returns. The attempt outcome is unchanged
/// in every case.
pub(in crate::commands) fn capture_attempt_quota(
    workdir: &Path,
    common_dir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    quota: &DispatchQuota,
) {
    let canonical_worktree = match canonical_worktree_text(workdir) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("gal usage: quota not recorded for attempt {attempt_id}: {error}");
            return;
        }
    };
    let identity =
        crate::commands::usage_capture::pipeline_run_identity(run_id, &canonical_worktree, plan_id);
    let store = match pipeline::usage::UsageStore::open(common_dir) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("gal usage: quota not recorded for attempt {attempt_id}: {error}");
            return;
        }
    };
    let snapshot =
        crate::commands::usage_capture::capture_quota(&store, &identity, Some(attempt_id), quota);
    eprintln!(
        "gal usage: account quota for attempt {attempt_id}: {}",
        crate::commands::usage_capture::quota_text(&snapshot, None)
    );
}
