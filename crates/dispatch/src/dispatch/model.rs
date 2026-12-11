use super::*;

pub(super) const COPILOT_TOKEN_VARS: &[&str] =
    &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];
pub(super) const CLAUDE_TOKEN_VARS: &[&str] = &["ANTHROPIC_API_KEY", "CLAUDE_API_KEY"];
pub(super) const CODEX_TOKEN_VARS: &[&str] = &["OPENAI_API_KEY", "CODEX_API_KEY"];
pub(super) const AGY_TOKEN_VARS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENERATIVE_AI_API_KEY",
];
pub(super) const OPENCODE_TOKEN_VARS: &[&str] = &["OPENCODE_API_KEY"];

/// Fixed grace period timeout cleanup waits for confirmed child exit, after
/// primary termination and again after the Windows-only `taskkill /F /T`
/// fallback. Never waited indefinitely — a `recv_timeout` bound on the
/// existing wait channel, not a blocking join.
pub(super) const CLEANUP_GRACE_PERIOD: Duration = Duration::from_secs(5);
pub(crate) const RECEIPT_LEASE_CLEANUP_MARKER: &str = "GAL_RECEIPT_LEASE_CLEANUP_FAILED";
pub const PIPELINE_ROOT: &str = ".dev/pipeline";
pub const LEASE_ROOT: &str = ".dev/pipeline/.locks";
pub(super) const SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE: usize = 20;
pub(super) const SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES: usize = 2048;
pub(super) const READINESS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const DEFAULT_RECEIPT_SNAPSHOT_MAX_BYTES: u64 = 1_048_576;
pub(super) const MAX_RECEIPT_SNAPSHOT_MAX_BYTES: u64 = 16_777_216;
pub(super) const MAX_RECEIPT_CONFIG_BYTES: u64 = 1_048_576;
pub(super) static ATTEMPT_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalState {
    /// Process exited 0; write-back verified.
    Completed,
    /// Process exited 0 but write-back not confirmed.
    NoReceipt,
    /// Not produced by the production dispatch path, retained for historical log vocabulary and match exhaustiveness.
    WorkdirEscape,
    /// Process exited 0, write-back verified, but workdir untouched (zero write) in implement phase.
    NoWriteback,
    /// Test or audit changed the assigned workdir.
    WorkdirChanged,
    /// Killed because timeout elapsed.
    Timeout,
    /// Timed out after producing zero output before the kill. Compatibility
    /// state token only — observed output alone does not establish a cause.
    TimeoutNoOutput,
    /// Timed out after producing some output before the kill. Compatibility
    /// state token only — observed output alone does not establish a cause.
    TimeoutMidrun,
    /// Non-zero exit code.
    DisconnectedPartial,
    /// Executor CLI not found in PATH.
    Unavailable,
}

impl TerminalState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NoReceipt => "no-receipt",
            Self::WorkdirEscape => "workdir-escape",
            Self::NoWriteback => "no-writeback",
            Self::WorkdirChanged => "workdir-changed",
            Self::Timeout => "timeout",
            Self::TimeoutNoOutput => "timeout-no-output",
            Self::TimeoutMidrun => "timeout-midrun",
            Self::DisconnectedPartial => "disconnected-partial",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Outcome of the dedicated stdin-writer thread, reported over a one-shot
/// channel so timeout evidence can distinguish a delivery stall from an
/// executor that received the full spec but simply emitted no output.
/// `Pending` means the main path checked before the writer reported back —
/// it is read non-blockingly (`try_recv`), never waited on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StdinDelivery {
    Complete,
    Failed,
    Pending,
}

impl StdinDelivery {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Failed => "failed",
            Self::Pending => "pending",
        }
    }
}

impl std::fmt::Display for TerminalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    Unauthenticated { hint: String },
    Unknown { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupDisposition {
    Confirmed,
    Retained,
    Unknown,
}

#[derive(Debug, Clone, Default)]
pub struct AttemptContext {
    pub attempt_token: Option<String>,
    pub canonical_prompt: Option<PathBuf>,
    pub evidence_contract: EvidenceContract,
    pub invocation: InvocationKind,
    pub route_digest: Option<String>,
    pub one_shot_route: Option<crate::routing::RoutedRouteBinding>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum InvocationKind {
    #[default]
    Pipeline,
    Generic {
        invocation_id: String,
    },
}

impl AttemptContext {
    pub fn with_canonical_prompt(mut self, prompt: PathBuf) -> AttemptContext {
        self.canonical_prompt = Some(prompt);
        self
    }

    pub fn with_routed_binding(
        mut self,
        binding: crate::routing::RoutedRouteBinding,
    ) -> AttemptContext {
        self.route_digest = Some(binding.digest().to_owned());
        self.one_shot_route = Some(binding);
        self
    }

    pub fn generic(invocation_id: &str, route_digest: Option<&str>) -> Self {
        Self {
            invocation: InvocationKind::Generic {
                invocation_id: invocation_id.to_owned(),
            },
            route_digest: route_digest.map(str::to_owned),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedStreamSummary {
    pub log_path: PathBuf,
    pub stored_bytes: u64,
    pub stored_sha256: String,
    pub discarded_bytes: u64,
    pub truncated: bool,
    pub tail: Vec<u8>,
}

#[derive(Debug)]
pub struct GenericOutcome {
    pub result: DispatchResult,
    pub stdout: BoundedStreamSummary,
    pub stderr: BoundedStreamSummary,
    pub journal_path: PathBuf,
    pub evidence_write_failed: bool,
    pub emergency_stderr: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UsageStreamDrain {
    pub retained: Vec<u8>,
    pub usage_events: Vec<String>,
    pub dropped_range: Option<(u64, u64)>,
    pub completeness: String,
    pub reasons: Vec<String>,
    pub first_output_ms: Option<u64>,
    pub last_output_ms: Option<u64>,
    pub read_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDiagnostics {
    pub dropped_range: Option<(u64, u64)>,
    pub completeness: String,
    pub reasons: Vec<String>,
    pub first_output_ms: Option<u64>,
    pub last_output_ms: Option<u64>,
    pub read_error: Option<String>,
}

impl From<&UsageStreamDrain> for StreamDiagnostics {
    fn from(value: &UsageStreamDrain) -> Self {
        Self {
            dropped_range: value.dropped_range,
            completeness: value.completeness.clone(),
            reasons: value.reasons.clone(),
            first_output_ms: value.first_output_ms,
            last_output_ms: value.last_output_ms,
            read_error: value.read_error.clone(),
        }
    }
}

pub(super) struct UsageStreamScanner {
    pub(super) result: UsageStreamDrain,
    line: Vec<u8>,
    offset: u64,
    line_start: u64,
    oversized: bool,
    saw_newline: bool,
    event_bytes: usize,
    first_non_whitespace: Option<u8>,
    limit: usize,
    started: std::time::Instant,
}

impl UsageStreamScanner {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            result: UsageStreamDrain {
                completeness: "complete".into(),
                ..Default::default()
            },
            line: Vec::new(),
            offset: 0,
            line_start: 0,
            oversized: false,
            saw_newline: false,
            event_bytes: 0,
            first_non_whitespace: None,
            limit,
            started: std::time::Instant::now(),
        }
    }

    pub(super) fn issue(&mut self, status: &str, reason: &str) {
        if status == "malformed" || self.result.completeness == "complete" {
            self.result.completeness = status.into();
        }
        if !self.result.reasons.iter().any(|r| r == reason) {
            self.result.reasons.push(reason.into());
        }
    }

    fn finish_line(&mut self) {
        if self.oversized {
            let range = self
                .result
                .dropped_range
                .get_or_insert((self.line_start, self.offset));
            range.1 = self.offset;
            self.issue("partial", "event-oversized");
        } else if !self.line.iter().all(u8::is_ascii_whitespace) {
            match serde_json::from_slice::<serde_json::Value>(&self.line) {
                Ok(value) if value.is_object() => {
                    let text = String::from_utf8_lossy(&self.line).into_owned();
                    if text.contains("usage")
                        || text.contains("tokens")
                        || text.contains("modelUsage")
                    {
                        if self.event_bytes.saturating_add(text.len() + 1) <= 16 * 1024 * 1024 {
                            self.event_bytes += text.len() + 1;
                            self.result.usage_events.push(text);
                        } else {
                            let range = self
                                .result
                                .dropped_range
                                .get_or_insert((self.line_start, self.offset));
                            range.1 = self.offset;
                            self.issue("partial", "event-budget-exceeded");
                        }
                    }
                }
                Err(_) if !self.result.usage_events.is_empty() => {
                    self.issue("malformed", "invalid-json-line")
                }
                _ => {}
            }
        }
        self.line.clear();
        self.oversized = false;
        self.line_start = self.offset;
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let now = self.started.elapsed().as_millis() as u64;
        self.result.first_output_ms.get_or_insert(now);
        self.result.last_output_ms = Some(now);
        let n = bytes
            .len()
            .min(self.limit.saturating_sub(self.result.retained.len()));
        self.result.retained.extend_from_slice(&bytes[..n]);
        for &byte in bytes {
            if self.first_non_whitespace.is_none() && !byte.is_ascii_whitespace() {
                self.first_non_whitespace = Some(byte);
            }
            self.offset += 1;
            if byte == b'\n' {
                self.saw_newline = true;
                self.finish_line();
            } else if !self.oversized {
                if self.line.len() == 1024 * 1024 {
                    self.oversized = true;
                    self.line.clear();
                } else {
                    self.line.push(byte);
                }
            }
        }
    }

    pub(super) fn finish(mut self) -> UsageStreamDrain {
        if !self.saw_newline
            && self.offset > self.limit as u64
            && self.first_non_whitespace == Some(b'{')
            && (self.oversized
                || serde_json::from_slice::<serde_json::Value>(&self.line)
                    .is_ok_and(|value| value.is_object()))
        {
            self.issue("partial", "single-document-oversized");
        }
        if self.offset > self.line_start && self.result.read_error.is_none() {
            self.finish_line();
        }
        self.result
    }
}

pub fn drain_usage_stream<R: std::io::Read>(mut reader: R, limit: usize) -> UsageStreamDrain {
    let mut scanner = UsageStreamScanner::new(limit);
    let mut chunk = [0; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => scanner.push(&chunk[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                scanner.issue("partial", "stream-read-error");
                scanner.result.read_error = Some(error.to_string());
                break;
            }
        }
    }
    scanner.finish()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EvidenceContract {
    #[default]
    V1,
    V2,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OwnershipVerdict {
    #[default]
    Owned,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessBirthIdentity {
    pub pid: u32,
    pub birth: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSessionProvenance {
    pub provider: String,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptSnapshot {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeObservationStatus {
    ObservedChange,
    Unchanged,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeObservation {
    pub status: WorktreeObservationStatus,
    pub sampled_before: String,
    pub sampled_after: String,
    pub before_paths_sha256: Option<String>,
    pub after_paths_sha256: Option<String>,
    pub changed_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct AttemptEvidence {
    pub provider_started: Option<bool>,
    pub availability: crate::availability::Availability,
    pub receipt_snapshot: Option<ReceiptSnapshot>,
    pub cleanup: CleanupDisposition,
    pub evidence_contract: EvidenceContract,
    pub attempt_id: Option<String>,
    pub prompt_sha256: Option<String>,
    pub spec_sha256: Option<String>,
    pub commit: Option<String>,
    pub process: Option<ProcessBirthIdentity>,
    pub ownership: OwnershipVerdict,
    pub provider_session: Option<ProviderSessionProvenance>,
    pub(crate) worktree_observation: Option<WorktreeObservation>,
}

impl AttemptEvidence {
    /// Evidence of an attempt that was refused before any provider started.
    /// Nothing is bound and no worktree was observed.
    pub fn refused_before_launch(
        availability: crate::availability::Availability,
        evidence_contract: EvidenceContract,
    ) -> Self {
        Self {
            provider_started: Some(false),
            availability,
            receipt_snapshot: None,
            cleanup: CleanupDisposition::Unknown,
            evidence_contract,
            attempt_id: None,
            prompt_sha256: None,
            spec_sha256: None,
            commit: None,
            process: None,
            ownership: OwnershipVerdict::Unknown,
            provider_session: None,
            worktree_observation: None,
        }
    }

    /// True only when the attempt was refused before launch: no provider started and no
    /// process was observed. An unknown start (`None`) is never a refusal.
    pub fn provider_never_started(&self) -> bool {
        self.provider_started == Some(false) && self.process.is_none()
    }

    pub fn worktree_observation(&self) -> Option<&WorktreeObservation> {
        self.worktree_observation.as_ref()
    }
}
