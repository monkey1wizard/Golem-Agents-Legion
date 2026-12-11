use super::*;
use pipeline::retry_handoff::{resolve_retry_handoff, write_retry_handoff};

/// Close one guarded phase. The regression terminal records are published
/// first, with the revision the coordinator is about to hold, and the
/// coordinator write that retires the driver envelope follows. An owner that
/// stops between the two leaves an open envelope next to complete terminal
/// records, which is the state explicit recovery accepts. A failed terminal
/// publication returns before the coordinator write, so the envelope stays open.
pub(in crate::commands) fn publish_guarded_close(
    state: &CoordinatorState,
    path: &Path,
    regression_driver: crate::commands::dispatch::RegressionDriver,
    phase: &str,
) -> Result<(), String> {
    regression_driver.close(state.revision)?;
    #[cfg(test)]
    test_engine::operation_record::recovery_stage("regression terminal published")?;
    atomic_write(path, &serde_json::to_vec_pretty(state).unwrap_or_default())
        .map_err(|e| format!("{phase} terminal persistence failed: {e}"))
}

/// Keep the task's retry handoff in step with one guarded `test` or `audit`
/// verdict. A failed verdict that schedules a retry or exhausts the ceiling
/// opens or refreshes that origin's block. A passing verdict resolves it. A
/// security or Protected Path stop writes nothing.
pub(super) fn sync_retry_handoff(
    state: &CoordinatorState,
    prompt: &Path,
    task: &str,
    phase: &str,
    verdict: PhaseVerdict,
) -> Result<(), String> {
    let origin = if phase == "test" { "TEST" } else { "AUDIT" };
    let text = fs::read_to_string(prompt)
        .map_err(|e| format!("{phase} handoff prompt unavailable: {e}"))?;
    let exhausted = matches!(
        &state.next_action,
        NextAction::Blocked { reason } if reason == "retry-limit-exhausted"
    );
    let retrying = matches!(state.next_action, NextAction::RetryTask { .. });
    let updated = match verdict {
        PhaseVerdict::Fail if retrying || exhausted => {
            let worktree = pipeline::support::worktree_root::current_worktree_root()
                .map_err(|e| format!("repository path unavailable: {e}"))?;
            let head = crate::commands::dispatch::host_head(&worktree)?;
            let date: String = gal_foundation::time::now_timestamp()
                .chars()
                .take(10)
                .collect();
            write_retry_handoff(
                &text,
                task,
                origin,
                &format!("{phase}-verdict-failed"),
                &date,
                &head,
            )
        }
        PhaseVerdict::Pass => resolve_retry_handoff(
            &text,
            task,
            origin,
            &format!("Cleared by a passing {origin} verdict."),
        ),
        _ => return Ok(()),
    };
    if updated != text {
        atomic_write(prompt, updated.as_bytes())
            .map_err(|e| format!("{phase} handoff persistence failed: {e}"))?;
    }
    Ok(())
}
