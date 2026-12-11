//! A repeated open of the same phase with a tier option changes the tier of the open host attempt
//! in place, while the attempt has no subagent work to protect.

use super::*;

/// What a tier update needs besides the attempt on disk.
pub struct HostAttemptTierUpdate<'a> {
    pub task_scope_dir: &'a Path,
    pub attempt_id: &'a str,
    pub phase: Phase,
    pub signals: crate::model_tier::TaskSignals,
    pub tier: crate::model_tier::ModelTier,
    pub reason: &'a str,
    pub routing_path: Option<&'a PathBuf>,
    /// True when the accepted prior attempt for this task failed at the standard tier.
    pub prior_standard_failure: bool,
    pub stdout_quiet: bool,
}

/// The tier change that an update published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAttemptTierUpdated {
    pub old_tier: String,
    pub new_tier: String,
    pub model: String,
    pub effort: Option<String>,
}

/// Whether the log of the attempt still reports the `started` terminal state.
fn host_attempt_log_is_open(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| {
        text.lines()
            .find(|line| line.starts_with("terminal_state:"))
            .is_some_and(|line| line.trim_end().ends_with("started"))
    })
}

/// Change the tier of an open host attempt. The attempt must be open, the worktree `HEAD` must
/// equal the open `HEAD`, and the working tree must equal its state at open. The change runs under
/// the custody lock of the attempt, appends one audit line, and deletes nothing. The error text
/// names the failed condition.
pub fn update_host_attempt_tier(
    request: &HostAttemptTierUpdate<'_>,
) -> Result<HostAttemptTierUpdated, String> {
    use crate::host_attempt_state::HostAttemptState;
    if request.phase == Phase::FinalizeReview {
        return Err("tier options do not apply to finalize-review".into());
    }
    let manifest_path =
        HostAttemptState::manifest_path_for(request.task_scope_dir, request.attempt_id)
            .map_err(|error| error.to_string())?;
    let _custody =
        HostAttemptState::acquire_custody_lock_for(request.task_scope_dir, request.attempt_id)
            .map_err(|_| "the attempt is in use by another command".to_owned())?;
    let state = HostAttemptState::load(&manifest_path, request.attempt_id)
        .map_err(|error| format!("the attempt manifest is unreadable: {error}"))?;
    if state.phase != request.phase.as_str() {
        return Err("the open attempt belongs to another phase".into());
    }
    if state.model_source == "explicit-one-shot" {
        return Err("the open attempt uses an explicit one-shot route".into());
    }
    let claim = manifest_path.with_extension("close-claim");
    if claim.exists() || !host_attempt_log_is_open(&state.log_path) {
        return Err("the attempt is no longer open".into());
    }
    let open_head = state
        .open_head
        .as_deref()
        .ok_or("the attempt has no recorded open HEAD")?;
    if host_worktree_head(&state.worktree).as_deref() != Some(open_head) {
        return Err("the worktree HEAD changed since the attempt opened".into());
    }
    let fingerprint = host_worktree_fingerprint(&state.worktree, &state.prompt)
        .ok_or("the worktree state cannot be read")?;
    if state.worktree_status_sha256.as_deref() != Some(fingerprint.0.as_str())
        || state.worktree_diff_sha256.as_deref() != Some(fingerprint.1.as_str())
    {
        return Err("the working tree changed since the attempt opened".into());
    }
    let mut signals = request.signals.clone();
    signals.phase = request.phase;
    signals.prior_failed_attempts = signals
        .prior_failed_attempts
        .max(state.failure_history.len());
    let decision = crate::model_tier::compute_tier(&signals)
        .and_then(|decision| {
            crate::model_tier::apply_override(
                decision,
                request.phase,
                Some(request.tier),
                Some(request.reason),
            )
        })
        .map_err(|error| error.to_string())?;
    let model = resolve_host_policy_model(&state.host, request.routing_path, &decision)
        .map_err(|()| "the host model policy is invalid".to_owned())?;
    let old_tier = state.tier.clone().unwrap_or_else(|| "unknown".to_owned());
    let mut updated = state.clone();
    updated.tier = Some(decision.tier.as_str().to_owned());
    updated.tier_source = Some(decision.source.as_str().to_owned());
    updated.override_reason = decision.override_reason.clone();
    updated.model = model.model.clone();
    updated.effort = model.effort.clone();
    updated.policy_applied = !model.inherited;
    let audit_path =
        HostAttemptState::tier_updates_path_for(request.task_scope_dir, request.attempt_id)
            .map_err(|error| error.to_string())?;
    let at_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let entry = serde_json::json!({
        "old_tier": old_tier,
        "new_tier": decision.tier.as_str(),
        "reason": request.reason,
        "at_unix_ms": at_unix_ms,
    });
    {
        use std::io::Write;
        let mut audit = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&audit_path)
            .map_err(|error| format!("the tier audit entry cannot be written: {error}"))?;
        writeln!(audit, "{entry}")
            .and_then(|()| audit.sync_all())
            .map_err(|error| format!("the tier audit entry cannot be written: {error}"))?;
    }
    updated
        .replace_at(request.task_scope_dir)
        .map_err(|error| format!("the attempt manifest cannot be updated: {error}"))?;
    let log = crate::dispatch::host_attempt_log_header(&updated, "started", None);
    atomic_host_write(&updated.log_path, log.as_bytes())?;
    for line in host_open_lines(
        &updated.attempt_id,
        decision.tier.as_str(),
        &model.model,
        model.effort.as_deref(),
        request.prior_standard_failure,
    ) {
        emit_line(request.stdout_quiet, &line);
    }
    eprintln!(
        "{}",
        host_workdir_line(&updated.attempt_id, &updated.worktree)
    );
    Ok(HostAttemptTierUpdated {
        old_tier,
        new_tier: decision.tier.as_str().to_owned(),
        model: model.model,
        effort: model.effort,
    })
}
