//! Zero-I/O failure triage.
//!
//! `triage` decides the disposition of one failed phase result from closed
//! input fields only. It reads and writes no file, starts no process and reads
//! no environment variable. The driver gathers the input and acts on the
//! returned disposition.

/// Same-role resend limit for format failures.
pub const FORMAT_RESEND_LIMIT: u32 = 2;

/// Same-role redispatch limit for executor failures.
pub const EXECUTOR_REDISPATCH_LIMIT: u32 = 2;

/// Kind of a failure that enters triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Format,
    Semantic,
    ExecutorFailure,
}

/// Closed triage input. Every field is an enum, a boolean or a count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureTriageInput {
    pub kind: FailureKind,
    pub format_resend_count: u32,
    pub executor_redispatch_count: u32,
    pub failed_count: u32,
    pub route_unresolvable: bool,
    pub security_failed: bool,
    pub high_or_critical_finding_open: bool,
    pub requires_out_of_allowlist_fix: bool,
}

impl FailureTriageInput {
    /// An input of the given kind with zero counts and no flags set.
    pub fn of_kind(kind: FailureKind) -> Self {
        Self {
            kind,
            format_resend_count: 0,
            executor_redispatch_count: 0,
            failed_count: 0,
            route_unresolvable: false,
            security_failed: false,
            high_or_critical_finding_open: false,
            requires_out_of_allowlist_fix: false,
        }
    }
}

/// Closed set of triage dispositions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureDisposition {
    FormatResendSameRole,
    FormatRepairByOrchestrator,
    ExecutorRedispatchSameRole,
    ExecutorFailureStop,
    EscalateArchitect,
    ArchitectFinalReport,
    EscalateHuman,
    InsufficientContext,
}

/// Decide the disposition of one failed phase result.
pub fn triage(input: &FailureTriageInput) -> FailureDisposition {
    if input.security_failed
        || input.high_or_critical_finding_open
        || input.requires_out_of_allowlist_fix
    {
        return FailureDisposition::EscalateHuman;
    }
    match input.kind {
        FailureKind::Format => {
            if input.format_resend_count < FORMAT_RESEND_LIMIT {
                FailureDisposition::FormatResendSameRole
            } else {
                FailureDisposition::FormatRepairByOrchestrator
            }
        }
        FailureKind::ExecutorFailure => {
            if input.route_unresolvable {
                FailureDisposition::ExecutorFailureStop
            } else if input.executor_redispatch_count < EXECUTOR_REDISPATCH_LIMIT {
                FailureDisposition::ExecutorRedispatchSameRole
            } else {
                FailureDisposition::ExecutorFailureStop
            }
        }
        FailureKind::Semantic => match input.failed_count {
            1 | 2 => FailureDisposition::EscalateArchitect,
            3 => FailureDisposition::ArchitectFinalReport,
            _ => FailureDisposition::InsufficientContext,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [FailureKind; 3] = [
        FailureKind::Format,
        FailureKind::Semantic,
        FailureKind::ExecutorFailure,
    ];

    #[test]
    fn triage_safety_flags_escalate_to_human() {
        for kind in KINDS {
            for count in 0..4 {
                for flag in 0..3 {
                    let mut input = FailureTriageInput::of_kind(kind);
                    input.format_resend_count = count;
                    input.executor_redispatch_count = count;
                    input.failed_count = count;
                    input.route_unresolvable = count % 2 == 0;
                    match flag {
                        0 => input.security_failed = true,
                        1 => input.high_or_critical_finding_open = true,
                        _ => input.requires_out_of_allowlist_fix = true,
                    }
                    assert_eq!(triage(&input), FailureDisposition::EscalateHuman);
                }
            }
        }
    }

    #[test]
    fn triage_format_resends_twice_then_orchestrator_repair() {
        let mut input = FailureTriageInput::of_kind(FailureKind::Format);
        for (count, expected) in [
            (0, FailureDisposition::FormatResendSameRole),
            (1, FailureDisposition::FormatResendSameRole),
            (2, FailureDisposition::FormatRepairByOrchestrator),
            (3, FailureDisposition::FormatRepairByOrchestrator),
        ] {
            input.format_resend_count = count;
            assert_eq!(triage(&input), expected, "count {count}");
        }
    }

    #[test]
    fn triage_executor_redispatches_twice_then_stops() {
        let mut input = FailureTriageInput::of_kind(FailureKind::ExecutorFailure);
        for (count, expected) in [
            (0, FailureDisposition::ExecutorRedispatchSameRole),
            (1, FailureDisposition::ExecutorRedispatchSameRole),
            (2, FailureDisposition::ExecutorFailureStop),
            (3, FailureDisposition::ExecutorFailureStop),
        ] {
            input.executor_redispatch_count = count;
            assert_eq!(triage(&input), expected, "count {count}");
        }
    }

    #[test]
    fn triage_unresolvable_route_stops_at_once() {
        let mut input = FailureTriageInput::of_kind(FailureKind::ExecutorFailure);
        input.route_unresolvable = true;
        for count in 0..4 {
            input.executor_redispatch_count = count;
            assert_eq!(triage(&input), FailureDisposition::ExecutorFailureStop);
        }
    }

    #[test]
    fn triage_semantic_counts_map_to_architect_dispositions() {
        let mut input = FailureTriageInput::of_kind(FailureKind::Semantic);
        for (count, expected) in [
            (1, FailureDisposition::EscalateArchitect),
            (2, FailureDisposition::EscalateArchitect),
            (3, FailureDisposition::ArchitectFinalReport),
        ] {
            input.failed_count = count;
            assert_eq!(triage(&input), expected, "count {count}");
        }
    }

    #[test]
    fn triage_other_combinations_are_insufficient_context() {
        let mut input = FailureTriageInput::of_kind(FailureKind::Semantic);
        for count in [0, 4, 9] {
            input.failed_count = count;
            assert_eq!(triage(&input), FailureDisposition::InsufficientContext);
        }
    }

    #[test]
    fn triage_counts_are_independent() {
        for other in 0..5 {
            let mut format = FailureTriageInput::of_kind(FailureKind::Format);
            format.executor_redispatch_count = other;
            format.failed_count = other;
            assert_eq!(triage(&format), FailureDisposition::FormatResendSameRole);

            let mut executor = FailureTriageInput::of_kind(FailureKind::ExecutorFailure);
            executor.format_resend_count = other;
            executor.failed_count = other;
            assert_eq!(
                triage(&executor),
                FailureDisposition::ExecutorRedispatchSameRole
            );

            let mut semantic = FailureTriageInput::of_kind(FailureKind::Semantic);
            semantic.failed_count = 1;
            semantic.format_resend_count = other;
            semantic.executor_redispatch_count = other;
            assert_eq!(triage(&semantic), FailureDisposition::EscalateArchitect);
        }
    }
}
