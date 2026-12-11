//! Pure decisions of a fix round: the authority fingerprint, the origin of a retry handoff and
//! the verdict of the fix-round guard. Nothing here reads a file or starts a process.

use crate::task_spec::FixAuthorityInputs;
use sha2::{Digest, Sha256};

/// Fingerprint of the stable fix authority inputs. Each field is length-prefixed, so two
/// different field splits never hash alike.
pub fn stable_fix_authority_fingerprint(inputs: &FixAuthorityInputs) -> String {
    let mut hasher = Sha256::new();
    for field in [
        inputs.task_id.as_bytes(),
        inputs.executor_phase.as_bytes(),
        inputs.handoff_heading.as_bytes(),
        inputs.task_goal.as_bytes(),
        inputs.problem.as_bytes(),
        inputs.next_human_step.as_bytes(),
        inputs.agent_contract.as_bytes(),
    ] {
        hasher.update(field.len().to_le_bytes());
        hasher.update(field);
    }
    hasher.update(inputs.affected_files.len().to_le_bytes());
    for path in &inputs.affected_files {
        hasher.update(path.len().to_le_bytes());
        hasher.update(path.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// Origin phase of a fix round, read from the ` / <PHASE>` suffix of its
/// `#### Retry Handoff — <task> / <PHASE>` heading.
pub fn handoff_origin_phase(heading: &str) -> Option<&str> {
    heading
        .trim()
        .rsplit_once(" / ")
        .map(|(_, phase)| phase.trim())
}

/// Verdict of the fix-round guard after a fix dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixRoundGuard {
    /// No guard error applies.
    Pass,
    /// A `TEST` or `AUDIT` fix round left its allowlisted files unchanged.
    FixRoundNoChange,
    /// An `IMPLEMENT` boundary repair changed allowlisted files.
    BoundaryRepairTouchedScope,
}

/// Decide the fix-round guard verdict. Only a `completed` dispatch is judged.
/// An `IMPLEMENT` origin is inverted: it fails when allowlisted files changed,
/// because a boundary repair that touched scope must not be committed silently.
/// Any other origin fails when allowlisted files stayed unchanged.
pub fn fix_round_guard(
    origin: &str,
    terminal_state: Option<&str>,
    before: &str,
    after: &str,
) -> FixRoundGuard {
    if terminal_state != Some("completed") {
        return FixRoundGuard::Pass;
    }
    let unchanged = before == after;
    match (origin == "IMPLEMENT", unchanged) {
        (true, false) => FixRoundGuard::BoundaryRepairTouchedScope,
        (true, true) => FixRoundGuard::Pass,
        (false, true) => FixRoundGuard::FixRoundNoChange,
        (false, false) => FixRoundGuard::Pass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tid(number: u32) -> String {
        format!("{}-{number:02}", "T")
    }

    #[test]
    fn fix_authority_fingerprint_uses_only_r4_fields() {
        let base = FixAuthorityInputs {
            task_id: tid(3),
            executor_phase: "implement".to_string(),
            handoff_heading: format!("#### Retry Handoff — {} / TEST", tid(3)),
            task_goal: "Repair the retry guard.".to_string(),
            affected_files: vec!["crates/cli/src/commands/dispatch.rs".to_string()],
            problem: "The retry replayed identical authority.".to_string(),
            next_human_step: "Hash only stable inputs.".to_string(),
            agent_contract: "contract bytes".to_string(),
        };
        let expected = stable_fix_authority_fingerprint(&base);
        for changed in [
            FixAuthorityInputs {
                task_goal: "A substantive task change.".to_string(),
                ..base.clone()
            },
            FixAuthorityInputs {
                problem: "A substantive handoff change.".to_string(),
                ..base.clone()
            },
            FixAuthorityInputs {
                agent_contract: "changed contract bytes".to_string(),
                ..base.clone()
            },
        ] {
            assert_ne!(expected, stable_fix_authority_fingerprint(&changed));
        }
    }

    #[test]
    fn tp05_fix_round_guard_is_origin_aware() {
        let same = "fingerprint-a";
        let changed = "fingerprint-b";
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("completed"), same, same),
            FixRoundGuard::Pass
        );
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("completed"), same, changed),
            FixRoundGuard::BoundaryRepairTouchedScope
        );
        assert_eq!(
            fix_round_guard("TEST", Some("completed"), same, same),
            FixRoundGuard::FixRoundNoChange
        );
        assert_eq!(
            fix_round_guard("TEST", Some("completed"), same, changed),
            FixRoundGuard::Pass
        );
        assert_eq!(
            fix_round_guard("AUDIT", Some("completed"), same, same),
            FixRoundGuard::FixRoundNoChange
        );
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("failed"), same, changed),
            FixRoundGuard::Pass
        );
        assert_eq!(
            fix_round_guard("TEST", None, same, same),
            FixRoundGuard::Pass
        );
    }

    #[test]
    fn tp05_handoff_origin_is_read_from_heading_suffix() {
        let task = tid(4);
        assert_eq!(
            handoff_origin_phase(&format!("#### Retry Handoff — {task} / IMPLEMENT")),
            Some("IMPLEMENT")
        );
        assert_eq!(
            handoff_origin_phase(&format!("#### Retry Handoff — {task} / TEST")),
            Some("TEST")
        );
        assert_eq!(handoff_origin_phase("no suffix here"), None);
    }
}
