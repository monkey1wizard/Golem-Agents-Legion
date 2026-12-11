use super::*;
use pipeline::support::git_dir::git_common_dir_in;

/// Reads the run's orchestrator binding from its preflight receipt. A run without a receipt has
/// no view, and an unreadable receipt is reported as unavailable rather than hidden.
pub(super) fn orchestrator_view(run_id: &str) -> Option<OrchestratorView> {
    match orchestrator::read_orchestrator_record(run_id) {
        Ok(None) => None,
        Ok(Some(OrchestratorRecord::Bound(recorded))) => Some(OrchestratorView::Bound {
            host_session: recorded.host_session,
            window_started_at: recorded.window_started_at,
        }),
        Ok(Some(OrchestratorRecord::Unavailable { reason })) => {
            Some(OrchestratorView::Unavailable { reason })
        }
        Err(error) => Some(OrchestratorView::Unavailable {
            reason: format!("the preflight receipt is unreadable: {error}"),
        }),
    }
}

/// Maps a capture or shared publication failure. Store failures keep their store mapping.
pub(super) fn capture_error(error: CaptureError) -> ReportError {
    match error {
        CaptureError::Store(error) => store_error(error),
        other => ReportError::Integrity(other.to_string()),
    }
}

/// Resolves the Git common directory that holds the usage store.
pub(super) fn git_common_dir() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot resolve the working directory: {error}"))?;
    git_common_dir_in(&cwd)
}
