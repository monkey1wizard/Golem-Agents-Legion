use super::*;

/// The in-process release of one fix redispatch. Only the driver builds it,
/// the same way as `RegressionDriver.fix_successor`, so a direct command line
/// call of `gal pipeline --phase implement --fix` is never released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::commands) struct FixReplayRelease {
    /// The `fix_fingerprint` of the executor-redispatch record.
    pub fingerprint: String,
    pub task: String,
    pub phase: String,
    /// The record names the last ended attempt of this task and phase, the
    /// evidence of that attempt is not a pass, and HEAD has not moved since
    /// that attempt started.
    pub last_attempt_holds: bool,
    /// `triage` returned a redispatch and the driver created the
    /// `<seq>.released` marker with a create-new write.
    pub marker_created: bool,
}

/// Whether the fix-mode replay check releases this dispatch. The four release
/// conditions must all hold. Without the in-process release it never does.
pub(in crate::commands) fn fix_replay_released(
    release: Option<&FixReplayRelease>,
    fingerprint: &str,
    task: &str,
) -> bool {
    release.is_some_and(|release| {
        release.fingerprint == fingerprint
            && release.task == task
            && release.phase == "fix"
            && release.last_attempt_holds
            && release.marker_created
    })
}

/// The fix operation of one guarded attempt, from its claim until its result.
pub(super) struct FixOperation {
    pub(super) attempt_dir: PathBuf,
    pub(super) base: serde_json::Value,
    pub(super) claim_sha256: String,
    pub(super) started: std::time::Instant,
    pub(super) crossed: bool,
    pub(super) host: bool,
}
