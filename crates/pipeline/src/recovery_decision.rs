//! The decisions of an implementation recovery that depend only on values the caller has read.
//! The reads stay with the caller, so each decision can be checked without a repository.

use serde_json::Value;

/// What a TEST or AUDIT entry does with the verification already placed for a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacedVerification {
    /// The placed evidence serves this entry, so the run ends without a new dispatch.
    Reuse,
    /// The entry dispatches and places its own verification.
    Place,
}

/// Decide what the `phase` entry does, given which verification phases are already placed.
pub fn placed_verification(
    phase: &str,
    test_placed: bool,
    audit_placed: bool,
) -> Result<PlacedVerification, String> {
    match (phase, test_placed, audit_placed) {
        ("test", true, _) | ("audit", true, true) => Ok(PlacedVerification::Reuse),
        ("audit", false, _) => {
            Err("implementation recovery requires normal TEST PASS before AUDIT".into())
        }
        _ => Ok(PlacedVerification::Place),
    }
}

/// The refusal of a seal whose verification is not placed.
pub const SEAL_REFUSAL: &str =
    "implementation recovery requires normal TEST PASS and AUDIT adoption APPROVE";

/// Decide whether a seal has the verification it needs. TEST is always owed, and AUDIT only when
/// `audit_owed` is true.
pub fn seal_requirements(
    test_placed: bool,
    audit_placed: bool,
    audit_owed: bool,
) -> Result<(), String> {
    if test_placed && (audit_placed || !audit_owed) {
        Ok(())
    } else {
        Err(SEAL_REFUSAL.into())
    }
}

/// What a publication does with the record that is already stored for its kind.
#[derive(Debug, PartialEq, Eq)]
pub enum RecordAction<'a> {
    /// The stored record holds the same sources, so it is kept and nothing new is written.
    Keep(&'a Value),
    /// No record is stored, so the new one is written.
    Create,
}

/// Decide what to do with the stored record of one kind, given the sources that were just read.
pub fn existing_record_action<'a>(
    existing: Option<&'a Value>,
    sources: &Value,
) -> Result<RecordAction<'a>, String> {
    match existing {
        Some(record) if record["sources"] == *sources => Ok(RecordAction::Keep(record)),
        Some(_) => Err("conflicting immutable implementation recovery evidence".into()),
        None => Ok(RecordAction::Create),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_test_entry_reuses_the_placed_test_evidence() {
        assert_eq!(
            placed_verification("test", true, false),
            Ok(PlacedVerification::Reuse)
        );
    }

    #[test]
    fn a_test_entry_without_placed_evidence_places_its_own() {
        assert_eq!(
            placed_verification("test", false, false),
            Ok(PlacedVerification::Place)
        );
    }

    #[test]
    fn an_audit_entry_reuses_the_placed_audit_evidence() {
        assert_eq!(
            placed_verification("audit", true, true),
            Ok(PlacedVerification::Reuse)
        );
    }

    #[test]
    fn an_audit_entry_after_a_placed_test_places_its_own() {
        assert_eq!(
            placed_verification("audit", true, false),
            Ok(PlacedVerification::Place)
        );
    }

    #[test]
    fn an_audit_entry_before_any_placed_test_is_refused() {
        for audit_placed in [false, true] {
            assert_eq!(
                placed_verification("audit", false, audit_placed),
                Err("implementation recovery requires normal TEST PASS before AUDIT".into())
            );
        }
    }

    #[test]
    fn a_seal_with_test_and_audit_is_accepted() {
        assert_eq!(seal_requirements(true, true, true), Ok(()));
    }

    #[test]
    fn a_seal_without_audit_is_refused_when_audit_is_owed() {
        assert_eq!(
            seal_requirements(true, false, true),
            Err(SEAL_REFUSAL.into())
        );
    }

    #[test]
    fn a_seal_without_audit_is_accepted_when_audit_is_not_owed() {
        assert_eq!(seal_requirements(true, false, false), Ok(()));
    }

    #[test]
    fn a_seal_without_test_is_refused() {
        for (audit_placed, audit_owed) in [(false, false), (true, true), (false, true)] {
            assert_eq!(
                seal_requirements(false, audit_placed, audit_owed),
                Err(SEAL_REFUSAL.into())
            );
        }
    }

    #[test]
    fn a_stored_record_with_the_same_sources_is_kept() {
        let record = json!({"sources": {"base": "a"}, "bytes": 1});
        assert_eq!(
            existing_record_action(Some(&record), &json!({"base": "a"})),
            Ok(RecordAction::Keep(&record))
        );
    }

    #[test]
    fn a_stored_record_with_other_sources_is_refused() {
        let record = json!({"sources": {"base": "a"}});
        assert_eq!(
            existing_record_action(Some(&record), &json!({"base": "b"})),
            Err("conflicting immutable implementation recovery evidence".into())
        );
    }

    #[test]
    fn a_missing_record_is_created() {
        assert_eq!(
            existing_record_action(None, &json!({"base": "a"})),
            Ok(RecordAction::Create)
        );
    }
}
