//! The evidence that one dispatch attempt log holds, as the pipeline gates read it, and the test
//! for a header value that names a real provider session.

use std::collections::BTreeMap;

/// One attempt log's binary-established evidence: parsed exclusively from the
/// log file's own header lines, never inferred from the filename or any
/// model-controlled field.
#[derive(Debug, Clone)]
pub struct AttemptEvidence {
    pub file_name: String,
    pub terminal_state: String,
    pub timestamp_start: String,
    pub evidence_contract: String,
    pub evidence_incomplete: bool,
    pub headers: BTreeMap<String, String>,
}

pub fn is_provider_session(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "none" | "unknown" | "null" | "n/a" | "na" | "placeholder" | "<none>"
        )
        && value != "00000000-0000-0000-0000-000000000000"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placeholder_is_not_a_provider_session() {
        for value in [
            "",
            " ",
            "none",
            "Unknown",
            "N/A",
            "<none>",
            "00000000-0000-0000-0000-000000000000",
        ] {
            assert!(!is_provider_session(value), "{value:?}");
        }
        assert!(is_provider_session("session-1"));
    }
}
