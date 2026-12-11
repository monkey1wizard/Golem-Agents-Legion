use super::*;
use pipeline::phase_failure::PhaseFailure;

/// Result of `pipeline_inner_body`. A failed exit always carries its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::commands) struct PhaseExit {
    code: ExitCode,
    pub(super) failure: Option<PhaseFailure>,
}

impl PhaseExit {
    pub(in crate::commands) fn success(code: ExitCode) -> Self {
        Self {
            code,
            failure: None,
        }
    }

    pub(in crate::commands) fn failure(code: ExitCode, failure: PhaseFailure) -> Self {
        Self {
            code,
            failure: Some(failure),
        }
    }

    pub(super) fn code(&self) -> ExitCode {
        self.code
    }
}

/// Exit of a step that ran before the executor started.
pub(super) fn pre_dispatch_exit(code: ExitCode) -> PhaseExit {
    if code == ExitCode::Success {
        PhaseExit::success(code)
    } else {
        PhaseExit::failure(code, PhaseFailure::Refused)
    }
}
