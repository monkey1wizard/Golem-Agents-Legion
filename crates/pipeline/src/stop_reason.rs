//! The reasons that a run records when it stops: the ones that need a human, the finalize steps
//! that stop on purpose, and the check that a recorded reason is one of them.

/// The human-required reason of a prompt over the runtime limit.
pub const PROMPT_SIZE_REASON: &str = "prompt-size-exceeded";
pub const HUMAN_REASONS: [&str; 6] = [
    "security-protected-path",
    "goal-gaps-blocked",
    "head-drift",
    "boundary-scope-decision",
    "convergence-human-repair",
    PROMPT_SIZE_REASON,
];

pub const FINALIZE_STOP_REASONS: [&str; 6] = [
    "ACCEPTANCE",
    "REVIEW",
    "RELEASE",
    "MERGE",
    "TEARDOWN",
    "CLOSE",
];

pub fn is_stop_reason(reason: &str) -> bool {
    [
        "design-defect",
        "retry-ceiling",
        "stop-at",
        "preflight-rejected",
        "task-quality-unanswered",
        "format-repair",
        "gal-defect",
    ]
    .contains(&reason)
        || HUMAN_REASONS.contains(&reason)
        || FINALIZE_STOP_REASONS.contains(&reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_closed_stop_reason_set() {
        for reason in [
            "design-defect",
            "retry-ceiling",
            "stop-at",
            "preflight-rejected",
            "task-quality-unanswered",
            "format-repair",
            "gal-defect",
        ]
        .into_iter()
        .chain(HUMAN_REASONS)
        .chain(FINALIZE_STOP_REASONS)
        {
            assert!(is_stop_reason(reason), "{reason}");
        }
        for reason in ["continue", "goal-verified", "human-required", "unknown"] {
            assert!(!is_stop_reason(reason), "{reason}");
        }
    }
}
