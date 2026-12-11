use super::*;
use crate::commands::report_capture::atomic_write;
use crate::commands::run_state::bounded_record::read_bounded;
use crate::commands::run_state::custody::{EntryLock, OperationCustody};
use crate::commands::run_state::plan_input::safe_scope;
use pipeline::coordinator::{CoordinatorState, ResumeHostSubagent};
use serde_json::json;

/// Publish custody only after the immutable host attempt and started log exist.
pub(in crate::commands) fn publish_host_checkpoint(
    _custody: &OperationCustody,
    manifest: &dispatch::host_attempt_state::HostAttemptState,
) -> Result<(), String> {
    let root = manifest
        .worktree
        .join(".dev/pipeline")
        .join(safe_scope(&manifest.prompt)?);
    let _lock =
        EntryLock::acquire(root.join(".coordinator-revision-lock")).map_err(|e| e.to_string())?;
    let path = root.join("coordinator.json");
    let mut state: CoordinatorState =
        serde_json::from_value(read_bounded(&path)?).map_err(|e| e.to_string())?;
    if manifest.prompt_sha256.as_deref() != Some(&state.prompt_sha256)
        || state
            .active_attempt
            .as_ref()
            .is_none_or(|a| a.attempt_id != manifest.attempt_id)
    {
        return Err("host checkpoint prompt or attempt mismatch".into());
    }
    let checkpoint_id = format!("host-{}", manifest.attempt_id);
    state
        .checkpoint_host_subagent(
            checkpoint_id.clone(),
            manifest.run_id.clone(),
            Some(host_head(&manifest.worktree)?),
        )
        .map_err(|e| e.to_string())?;
    atomic_write(
        &path,
        &serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let checkpoint = state.checkpoint.as_ref().unwrap();
    let binding = ResumeHostSubagent {
        checkpoint_id,
        expected_revision: state.revision,
        run_id: manifest.run_id.clone(),
        task_id: manifest.task.clone(),
        phase: manifest.phase.clone(),
        attempt_id: manifest.attempt_id.clone(),
        session_ref: "<session_ref>".into(),
        prompt_sha256: checkpoint.prompt_sha256.clone(),
        execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
        commit: checkpoint.commit.clone(),
        route_binding: None,
    };
    println!(
        "CLOSE: gal pipeline '{}' --require-codex-stop-v1 '{}'",
        manifest.prompt.display(),
        json!({"kind":"resume_host_subagent","binding":binding})
    );
    Ok(())
}
