//! Classification of a failed phase dispatch. Nothing here reads a file or starts a process.

/// Kind of one failed `pipeline_inner_body` exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhaseFailure {
    /// Refused before the executor started.
    Refused,
    /// The payload has a format problem.
    Format,
    /// The executor failed or the write-back path failed apart from the payload.
    Executor,
    /// The route could not be resolved. Carries the dispatch reason.
    RouteUnresolvable(String),
    /// Not a triage failure. The current behavior stays.
    Unclassified,
    /// The two-round format repair budget is used up.
    RepairRoundsExhausted,
}

/// Routing reasons that mean the route could not be resolved, per dispatch mode.
/// Host mode opens the host attempt before it reads the routing table, so only
/// `routing-invalid` can happen there.
pub fn route_unresolvable_reason(reason: Option<&str>, host: bool) -> Option<String> {
    let reason = reason?;
    let unresolvable = if host {
        reason == "routing-invalid"
    } else {
        matches!(reason, "no-routing" | "routing-invalid")
    };
    unresolvable.then(|| reason.to_owned())
}

/// Executor terminal states that allow a same-role redispatch.
pub const REDISPATCHABLE_TERMINAL_STATES: [&str; 7] = [
    "timeout",
    "timeout-no-output",
    "timeout-midrun",
    "disconnected-partial",
    "unavailable",
    "no-receipt",
    "no-writeback",
];

/// Kind of a failed dispatch result, read from its exit, terminal state and
/// reason. Returns `None` when the dispatch itself succeeded.
pub fn dispatch_result_failure(
    exit_code: u8,
    terminal_state: Option<&str>,
    reason: Option<&str>,
    host: bool,
) -> Option<PhaseFailure> {
    if exit_code == 0 {
        return None;
    }
    Some(match terminal_state {
        Some(state) if REDISPATCHABLE_TERMINAL_STATES.contains(&state) => PhaseFailure::Executor,
        Some(_) => PhaseFailure::Unclassified,
        None => route_unresolvable_reason(reason, host)
            .map(PhaseFailure::RouteUnresolvable)
            .unwrap_or(PhaseFailure::Unclassified),
    })
}

/// Why `prepare_bounded_phase_receipt` refused a receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedReceiptError {
    /// The receipt has a format problem, such as a bad `Verdict` value.
    Format(String),
    /// A scope gap or a binding mismatch. Not a triage failure.
    Unclassified(String),
}

impl BoundedReceiptError {
    pub fn phase_failure(&self) -> PhaseFailure {
        match self {
            Self::Format(_) => PhaseFailure::Format,
            Self::Unclassified(_) => PhaseFailure::Unclassified,
        }
    }
}

impl std::fmt::Display for BoundedReceiptError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Format(message) | Self::Unclassified(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for BoundedReceiptError {
    fn from(message: String) -> Self {
        Self::Format(message)
    }
}

impl From<&str> for BoundedReceiptError {
    fn from(message: &str) -> Self {
        Self::Format(message.to_owned())
    }
}

impl From<crate::task_spec::VerdictError> for BoundedReceiptError {
    fn from(error: crate::task_spec::VerdictError) -> Self {
        Self::Format(error.verdict_message().to_owned())
    }
}

impl From<BoundedReceiptError> for String {
    fn from(error: BoundedReceiptError) -> Self {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_kind_every_failure_exit_has_a_typed_result() {
        for host in [false, true] {
            assert_eq!(
                dispatch_result_failure(0, Some("completed"), None, host),
                None
            );
            for state in REDISPATCHABLE_TERMINAL_STATES {
                assert_eq!(
                    dispatch_result_failure(1, Some(state), None, host),
                    Some(PhaseFailure::Executor),
                    "{state}"
                );
            }
            for state in ["workdir-escape", "workdir-changed", "completed"] {
                assert_eq!(
                    dispatch_result_failure(1, Some(state), None, host),
                    Some(PhaseFailure::Unclassified),
                    "{state}"
                );
            }
            assert_eq!(
                dispatch_result_failure(1, None, Some("spawn-failed"), host),
                Some(PhaseFailure::Unclassified)
            );
        }
        assert_eq!(
            BoundedReceiptError::Format("verdict".into()).phase_failure(),
            PhaseFailure::Format
        );
        assert_eq!(
            BoundedReceiptError::Unclassified("scope-gap".into()).phase_failure(),
            PhaseFailure::Unclassified
        );
    }

    #[test]
    fn failure_kind_route_unresolvable_is_judged_per_mode() {
        for reason in ["no-routing", "routing-invalid"] {
            assert_eq!(
                dispatch_result_failure(2, None, Some(reason), false),
                Some(PhaseFailure::RouteUnresolvable(reason.into()))
            );
        }
        assert_eq!(
            dispatch_result_failure(2, None, Some("routing-invalid"), true),
            Some(PhaseFailure::RouteUnresolvable("routing-invalid".into()))
        );
        // Host mode opens the host attempt before it reads the routing table.
        assert_eq!(
            dispatch_result_failure(2, None, Some("no-routing"), true),
            Some(PhaseFailure::Unclassified)
        );
        assert_eq!(route_unresolvable_reason(Some("no-routing"), true), None);
        assert_eq!(
            route_unresolvable_reason(Some("routing-invalid"), true),
            Some("routing-invalid".into())
        );
        assert_eq!(route_unresolvable_reason(None, false), None);
    }

    #[test]
    fn a_bounded_receipt_error_renders_its_message_and_converts_from_text() {
        let error = BoundedReceiptError::from("bad verdict");
        assert_eq!(error, BoundedReceiptError::Format("bad verdict".into()));
        assert_eq!(String::from(error), "bad verdict");
        assert_eq!(
            BoundedReceiptError::Unclassified("gap".into()).to_string(),
            "gap"
        );
    }
}
