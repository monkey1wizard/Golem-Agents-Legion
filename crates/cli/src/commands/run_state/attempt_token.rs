//! The token that names one dispatch attempt of a run.

/// A token that names one dispatch attempt. It is unique within a process run.
pub(in crate::commands) fn new_attempt_token() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
