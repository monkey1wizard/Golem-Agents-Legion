//! Subprocess spawn + stdin feed + process-tree timeout + durable executor log.
//!
//! # Terminal state vocabulary
//!
//! | State                | Meaning                                              |
//! |----------------------|------------------------------------------------------|
//! | `completed`          | Exit 0 (write-back verification)      |
//! | `no-receipt`         | Exit 0 but write-back not confirmed   |
//! | `workdir-escape`     | Not produced by the production dispatch path, retained for historical log vocabulary and match exhaustiveness |
//! | `timeout`            | Process killed because `timeout_secs` elapsed        |
//! | `disconnected-partial` | Non-zero exit code                                 |
//! | `unavailable`        | Executor CLI not found in PATH                       |
//!
//! # Log file format
//!
//! `<log_dir>/<epoch_secs>-<subsec_nanos>-<attempt_seq>-<task_id>-<phase>-<executor>.log`
//!
//! The `<subsec_nanos>-<attempt_seq>` pair makes the path collision-safe. Within
//! one process the `attempt_seq` monotonic counter alone guarantees distinct paths,
//! even for two attempts in the same nanosecond. Across two concurrent `gal`
//! processes the counter does not help (each starts at 0), so `subsec_nanos` is
//! what separates them there — a same-nanosecond cross-process collision is
//! astronomically unlikely but not impossible, which is acceptable because
//! concurrent plans are isolated by worktree and rarely share a log directory.
//!
//! # Marker-before-spawn
//!
//! Before any availability check or process spawn, [`spawn_executor`] allocates the
//! unique attempt path above and durably writes a `terminal_state: started` marker
//! there. Marker-write failure prevents spawn (propagated as [`DispatchError`]).
//! On terminal completion the SAME path is rewritten with the full log content; if
//! that terminal rewrite fails, the file is left holding the `started` marker — this
//! residue is intentional evidence of an unterminated attempt, not a bug.
//!
//! Header lines (always present before stdout/stderr sections):
//! ```text
//! GAL-DISPATCH-LOG v1
//! timestamp_start: <ISO-8601>
//! timestamp_end:   <ISO-8601>
//! duration_ms:     <u64>
//! executor:        <name>
//! phase:           <implement|test|audit|verify>
//! task_id:         <T-NN>
//! git_branch:      <branch>
//! git_head:        <sha7>
//! exit_code:       <i32 or "none">
//! actual_model:    <model-id>
//! workdir_dirty_at_dispatch: <JSON path array | truncated | unavailable> (implement only)
//! terminal_state:  <state>
//! session_id:      <uuid or "none">
//! ---STDOUT---
//! ...
//! ---STDERR---
//! ...
//! ```

use sha2::{Digest, Sha256};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use thiserror::Error;

use crate::executors::{self, NativeUsage, UsageCapability};
use crate::quota::QuotaObservation;
use crate::usage::{ModelRecord, TokenUsage, UsageObservation};

const COPILOT_TOKEN_VARS: &[&str] = &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];
const CLAUDE_TOKEN_VARS: &[&str] = &["ANTHROPIC_API_KEY", "CLAUDE_API_KEY"];
const CODEX_TOKEN_VARS: &[&str] = &["OPENAI_API_KEY", "CODEX_API_KEY"];
const AGY_TOKEN_VARS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENERATIVE_AI_API_KEY",
];
const OPENCODE_TOKEN_VARS: &[&str] = &["OPENCODE_API_KEY"];

/// Fixed grace period timeout cleanup waits for confirmed child exit, after
/// primary termination and again after the Windows-only `taskkill /F /T`
/// fallback. Never waited indefinitely — a `recv_timeout` bound on the
/// existing wait channel, not a blocking join.
const CLEANUP_GRACE_PERIOD: Duration = Duration::from_secs(5);
pub(crate) const RECEIPT_LEASE_CLEANUP_MARKER: &str = "GAL_RECEIPT_LEASE_CLEANUP_FAILED";
pub const PIPELINE_ROOT: &str = ".dev/pipeline";
pub const LEASE_ROOT: &str = ".dev/pipeline/.locks";
const SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE: usize = 20;
const SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES: usize = 2048;
const READINESS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_RECEIPT_SNAPSHOT_MAX_BYTES: u64 = 1_048_576;
const MAX_RECEIPT_SNAPSHOT_MAX_BYTES: u64 = 16_777_216;
const MAX_RECEIPT_CONFIG_BYTES: u64 = 1_048_576;
static ATTEMPT_SEQ: AtomicU64 = AtomicU64::new(0);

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
enum StdinDelivery {
    Complete,
    Failed,
    Pending,
}

impl StdinDelivery {
    fn as_str(self) -> &'static str {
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

struct UsageStreamScanner {
    result: UsageStreamDrain,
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
    fn new(limit: usize) -> Self {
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

    fn issue(&mut self, status: &str, reason: &str) {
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

    fn push(&mut self, bytes: &[u8]) {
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

    fn finish(mut self) -> UsageStreamDrain {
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

    pub fn worktree_observation(&self) -> Option<&WorktreeObservation> {
        self.worktree_observation.as_ref()
    }
}

pub struct PromptWriterLease {
    lock_path: PathBuf,
    owner_token: String,
    retained: bool,
    released: bool,
}

pub(crate) struct OrdinaryHostLeaseSnapshot {
    receipt: Option<(PathBuf, Vec<u8>)>,
    prompt: (PathBuf, Vec<u8>),
}

pub(crate) fn validate_ordinary_host_leases(
    workdir: &Path,
    prompt: &Path,
    receipt: &Path,
    owner_token: &str,
) -> Result<OrdinaryHostLeaseSnapshot, DispatchError> {
    let workdir = workdir
        .canonicalize()
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let prompt = absolute_lexical(prompt)
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?
        .canonicalize()
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let receipt = absolute_lexical(receipt)
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let expected_owner = sanitize_header_value(owner_token);
    let prompt_lock = workdir
        .join(LEASE_ROOT)
        .join("prompt-writers")
        .join(format!("{:016x}.lock", receipt_lock_hash(&prompt)));
    reject_link_components_absolute(&prompt_lock)?;
    let prompt_bytes = std::fs::read(&prompt_lock).map_err(|error| {
        DispatchError::ReceiptPrepare(format!("cannot read prompt lease: {error}"))
    })?;
    let prompt_text =
        std::str::from_utf8(&prompt_bytes).map_err(|_| DispatchError::LeaseOwnerMismatch)?;
    let prompt_record = exact_lease_record(
        prompt_text,
        &[
            "owner_token",
            "prompt",
            "workdir",
            "receipt",
            "dispatcher_pid",
            "start_identity",
        ],
    )?;
    let recorded_receipt = prompt_record
        .get("receipt")
        .ok_or(DispatchError::LeaseOwnerMismatch)?;
    if prompt_record.get("owner_token") != Some(&expected_owner)
        || !recovery_path_matches(prompt_record.get("prompt").map(String::as_str), &prompt)
        || !recovery_path_matches(prompt_record.get("workdir").map(String::as_str), &workdir)
        || !recovery_path_matches(Some(recorded_receipt), &receipt)
        || prompt_record
            .get("dispatcher_pid")
            .and_then(|pid| pid.parse::<u32>().ok())
            != owner_token
                .strip_prefix("host_")
                .and_then(|value| value.split_once('_'))
                .and_then(|(pid, _)| pid.parse::<u32>().ok())
        || !prompt_record
            .get("start_identity")
            .and_then(|identity| identity.split_once(':'))
            .is_some_and(|(pid, timestamp)| {
                !timestamp.is_empty()
                    && pid.parse::<u32>().ok()
                        == owner_token
                            .strip_prefix("host_")
                            .and_then(|value| value.split_once('_'))
                            .and_then(|(pid, _)| pid.parse::<u32>().ok())
            })
    {
        return Err(DispatchError::LeaseOwnerMismatch);
    }
    let recorded_receipt = absolute_lexical(Path::new(recorded_receipt))
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let receipt_lock = workdir.join(LEASE_ROOT).join(format!(
        "{:016x}.lock",
        receipt_lock_hash(&recorded_receipt)
    ));
    reject_link_components_absolute(&receipt_lock)?;
    let receipt_snapshot = match std::fs::read(&receipt_lock) {
        Ok(bytes) => {
            let text =
                std::str::from_utf8(&bytes).map_err(|_| DispatchError::LeaseOwnerMismatch)?;
            let record = exact_lease_record(text, &["receipt", "owner_token"])?;
            if !recovery_path_matches(record.get("receipt").map(String::as_str), &receipt)
                || record.get("owner_token") != Some(&expected_owner)
            {
                return Err(DispatchError::LeaseOwnerMismatch);
            }
            Some((receipt_lock, bytes))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(DispatchError::ReceiptPrepare(error.to_string())),
    };
    Ok(OrdinaryHostLeaseSnapshot {
        receipt: receipt_snapshot,
        prompt: (prompt_lock, prompt_bytes),
    })
}

pub(crate) fn release_ordinary_host_leases(
    snapshot: OrdinaryHostLeaseSnapshot,
) -> Result<(), DispatchError> {
    if let Some((path, bytes)) = snapshot.receipt {
        reject_link_components_absolute(&path)?;
        if std::fs::read(&path).map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))?
            != bytes
        {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        std::fs::remove_file(&path)
            .map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))?;
    }
    let (path, bytes) = snapshot.prompt;
    reject_link_components_absolute(&path)?;
    if std::fs::read(&path).map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))?
        != bytes
    {
        return Err(DispatchError::LeaseOwnerMismatch);
    }
    std::fs::remove_file(&path).map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))
}

fn exact_lease_record<'a>(
    text: &'a str,
    expected_keys: &[&str],
) -> Result<std::collections::BTreeMap<&'a str, String>, DispatchError> {
    let mut record = std::collections::BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or(DispatchError::LeaseOwnerMismatch)?;
        if !expected_keys.contains(&key) || record.insert(key, value.to_owned()).is_some() {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
    }
    if record.len() != expected_keys.len() {
        return Err(DispatchError::LeaseOwnerMismatch);
    }
    Ok(record)
}

fn recovery_path_matches(actual: Option<&str>, expected: &Path) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    let actual = normalize_lexical(Path::new(actual));
    #[cfg(windows)]
    {
        let strip_extended = |path: &Path| {
            let rendered = path.to_string_lossy();
            let rendered = rendered.strip_prefix(r"\\?\").unwrap_or(&rendered);
            rendered.replace('/', "\\")
        };
        // An 8.3 short name and its long form name the same directory, so
        // compare the resolved existing prefixes when the spellings differ.
        strip_extended(&actual) == strip_extended(expected)
            || strip_extended(&resolve_existing_prefix(&actual))
                == strip_extended(&resolve_existing_prefix(expected))
    }
    #[cfg(not(windows))]
    {
        actual == expected
    }
}

/// Canonicalizes the longest existing ancestor of `path` and appends the rest.
/// Returns `path` unchanged when no ancestor resolves.
#[cfg(windows)]
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(resolved) = cursor.canonicalize() {
            return tail
                .iter()
                .rev()
                .fold(resolved, |base, part| base.join(part));
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                cursor = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}
impl PromptWriterLease {
    pub fn reattach(
        workdir: &Path,
        prompt: &Path,
        owner_token: &str,
    ) -> Result<Self, DispatchError> {
        let wd = workdir
            .canonicalize()
            .map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
        let prompt = absolute_lexical(prompt)
            .map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?
            .canonicalize()
            .map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
        let path = wd
            .join(LEASE_ROOT)
            .join("prompt-writers")
            .join(format!("{:016x}.lock", receipt_lock_hash(&prompt)));
        let expected = sanitize_header_value(owner_token);
        let body = std::fs::read_to_string(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DispatchError::LeaseMissing
            } else {
                DispatchError::ReceiptPrepare(e.to_string())
            }
        })?;
        let expected_line = format!("owner_token={expected}");
        if body.lines().next() != Some(expected_line.as_str()) {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        Ok(Self {
            lock_path: path,
            owner_token: expected,
            retained: false,
            released: false,
        })
    }
}
impl PromptWriterLease {
    pub fn release_confirmed(&mut self) -> Result<(), DispatchError> {
        if self.retained || self.released {
            return Ok(());
        }
        reject_link_components_absolute(&self.lock_path)?;
        let body = std::fs::read_to_string(&self.lock_path).map_err(|e| {
            DispatchError::ReceiptCleanup(format!("'{}': {e}", self.lock_path.display()))
        })?;
        if body.lines().next() != Some(format!("owner_token={}", self.owner_token).as_str()) {
            return Err(DispatchError::ReceiptCleanup(format!(
                "prompt lease ownership changed for '{}'",
                self.lock_path.display()
            )));
        }
        std::fs::remove_file(&self.lock_path).map_err(|e| {
            DispatchError::ReceiptCleanup(format!("'{}': {e}", self.lock_path.display()))
        })?;
        self.released = true;
        Ok(())
    }
    pub fn retain(&mut self) {
        self.retained = true;
    }
}

pub fn acquire_prompt_writer_lease(
    workdir: &Path,
    prompt: &Path,
    receipt: Option<&Path>,
    owner_token: &str,
) -> Result<PromptWriterLease, DispatchError> {
    let canonical_workdir = workdir
        .canonicalize()
        .map_err(|e| DispatchError::ReceiptPrepare(format!("cannot canonicalize workdir: {e}")))?;
    let prompt_absolute =
        absolute_lexical(prompt).map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
    reject_link_components_absolute(&prompt_absolute)?;
    let canonical_prompt = prompt_absolute
        .canonicalize()
        .map_err(|e| DispatchError::ReceiptPrepare(format!("cannot canonicalize prompt: {e}")))?;
    let root = canonical_workdir.join(LEASE_ROOT).join("prompt-writers");
    std::fs::create_dir_all(&root).map_err(|e| {
        DispatchError::ReceiptPrepare(format!("cannot create prompt lease root: {e}"))
    })?;
    reject_link_components_absolute(&root)?;
    let hash = receipt_lock_hash(&canonical_prompt);
    let lock_path = root.join(format!("{hash:016x}.lock"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| {
            DispatchError::ReceiptPrepare(format!(
                "prompt writer lease conflict '{}': {e}",
                lock_path.display()
            ))
        })?;
    let identity = format!("{}:{}", std::process::id(), utc_now_iso8601());
    let owner_token = sanitize_header_value(owner_token);
    let body = format!(
        "owner_token={owner_token}\nprompt={}\nworkdir={}\nreceipt={}\ndispatcher_pid={}\nstart_identity={}\n",
        canonical_prompt.display(),
        canonical_workdir.display(),
        receipt.map(|p| p.display().to_string()).unwrap_or_default(),
        std::process::id(),
        identity
    );
    if let Err(e) = file.write_all(body.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(&lock_path);
        return Err(DispatchError::ReceiptPrepare(format!(
            "cannot initialize prompt lease: {e}"
        )));
    }
    Ok(PromptWriterLease {
        lock_path,
        owner_token,
        retained: false,
        released: false,
    })
}

impl PromptWriterLease {
    pub(crate) fn acquire_or_reattach_same_owner(
        workdir: &Path,
        prompt: &Path,
        receipt: Option<&Path>,
        owner_token: &str,
    ) -> Result<(Self, bool), DispatchError> {
        let canonical_workdir = workdir.canonicalize().map_err(|e| {
            DispatchError::ReceiptPrepare(format!("cannot canonicalize workdir: {e}"))
        })?;
        let prompt_absolute =
            absolute_lexical(prompt).map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
        reject_link_components_absolute(&prompt_absolute)?;
        let canonical_prompt = prompt_absolute.canonicalize().map_err(|e| {
            DispatchError::ReceiptPrepare(format!("cannot canonicalize prompt: {e}"))
        })?;
        let lease_root = canonical_workdir.join(LEASE_ROOT);
        reject_link_components_absolute(&lease_root)?;
        let root = lease_root.join("prompt-writers");
        std::fs::create_dir_all(&root).map_err(|e| {
            DispatchError::ReceiptPrepare(format!("cannot create prompt lease root: {e}"))
        })?;
        reject_link_components_absolute(&root)?;
        let hash = receipt_lock_hash(&canonical_prompt);
        let lock_path = root.join(format!("{hash:016x}.lock"));
        reject_link_components_absolute(&lock_path)?;
        let owner_token = sanitize_header_value(owner_token);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let identity = format!("{}:{}", std::process::id(), utc_now_iso8601());
                let body = format!(
                    "owner_token={owner_token}\nprompt={}\nworkdir={}\nreceipt={}\ndispatcher_pid={}\nstart_identity={}\n",
                    canonical_prompt.display(),
                    canonical_workdir.display(),
                    receipt.map(|p| p.display().to_string()).unwrap_or_default(),
                    std::process::id(),
                    identity
                );
                if let Err(e) = file.write_all(body.as_bytes()) {
                    drop(file);
                    let _ = std::fs::remove_file(&lock_path);
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "cannot initialize prompt lease: {e}"
                    )));
                }
                Ok((
                    Self {
                        lock_path,
                        owner_token,
                        retained: false,
                        released: false,
                    },
                    true,
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                reject_link_components_absolute(&lock_path)?;
                let metadata = std::fs::symlink_metadata(&lock_path)
                    .map_err(|_| DispatchError::LeaseOwnerMismatch)?;
                if metadata_is_link_like(&metadata) || !metadata.is_file() {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                let body = std::fs::read_to_string(&lock_path).map_err(|read_err| {
                    if read_err.kind() == std::io::ErrorKind::NotFound {
                        DispatchError::LeaseMissing
                    } else {
                        DispatchError::ReceiptPrepare(read_err.to_string())
                    }
                })?;
                if body.lines().next() != Some(format!("owner_token={owner_token}").as_str()) {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                let record = exact_lease_record(
                    &body,
                    &[
                        "owner_token",
                        "prompt",
                        "workdir",
                        "receipt",
                        "dispatcher_pid",
                        "start_identity",
                    ],
                )?;
                let resolve_against_workdir = |raw: &Path| {
                    if raw.is_absolute() {
                        normalize_lexical(raw)
                    } else {
                        normalize_lexical(&canonical_workdir.join(raw))
                    }
                };
                let receipt_matches = match (receipt, record.get("receipt").map(String::as_str)) {
                    (Some(expected), Some(recorded)) if !recorded.is_empty() => {
                        recovery_path_matches(
                            Some(&resolve_against_workdir(Path::new(recorded)).to_string_lossy()),
                            &resolve_against_workdir(expected),
                        )
                    }
                    (None, Some(recorded)) => recorded.is_empty(),
                    _ => false,
                };
                if record.get("owner_token") != Some(&owner_token)
                    || !recovery_path_matches(
                        record.get("prompt").map(String::as_str),
                        &canonical_prompt,
                    )
                    || !recovery_path_matches(
                        record.get("workdir").map(String::as_str),
                        &canonical_workdir,
                    )
                    || !receipt_matches
                    || record
                        .get("dispatcher_pid")
                        .and_then(|pid| pid.parse::<u32>().ok())
                        .is_none_or(|pid| pid == 0)
                    || record
                        .get("start_identity")
                        .is_none_or(|identity| identity.is_empty())
                {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                Ok((
                    Self {
                        lock_path,
                        owner_token,
                        retained: false,
                        released: false,
                    },
                    false,
                ))
            }
            Err(e) => Err(DispatchError::ReceiptPrepare(format!(
                "prompt writer lease conflict '{}': {e}",
                lock_path.display()
            ))),
        }
    }
}

/// Coupled contract-provenance value: the control-node absolute path a phase
/// contract was read from, and which resolution tier produced it
/// (`workdir`/`ancestor`/`exe-side`/`embedded`). Kept as one value so path and
/// source can never diverge as it moves from `DispatchArgs` into `SpawnConfig`
/// and on into markers/logs. Set programmatically only (never an argv flag) —
/// `None` for raw/direct dispatch, which stays byte-compatible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractProvenance {
    pub path: PathBuf,
    pub source: String,
}

/// Full configuration for one dispatch invocation.
#[derive(Debug, Clone)]
pub struct SpawnConfig {
    /// CLI executable name (e.g. "claude", "codex"). Must be findable in PATH.
    pub executor: String,
    /// Arguments passed to the executor *before* stdin spec injection.
    pub executor_args: Vec<String>,
    /// Task spec written to the executor's stdin.
    /// For adapters that embed the spec in args (e.g. copilot `-p`), this should be empty.
    pub spec: String,
    /// Working directory for the spawned process.
    pub workdir: PathBuf,
    /// Kill threshold in seconds (hard wall-clock limit).
    pub timeout_secs: u64,
    /// Task identifier (e.g. "T-NN") — used in log filename and header.
    pub task_id: String,
    /// Pipeline phase string (e.g. "implement") — used in log filename and header.
    pub phase: String,
    /// Actual model injected (for log header transparency).
    pub actual_model: String,
    /// Directory where executor logs are written.
    /// Defaults to `<workdir>/.dev/pipeline/<yyyymmdd>/test-direct/` when constructed via [`SpawnConfig::default_log_dir`].
    pub log_dir: PathBuf,
    /// Path of the file the executor is expected to write back to.
    ///
    /// When `Some`, terminal state is only `Completed` if this file exists and is
    /// non-empty after a successful exit (exit 0). Otherwise it is downgraded to
    /// `NoReceipt`. When `None`, receipt verification is skipped and a successful
    /// exit is always recorded as `Completed`.
    pub receipt_path: Option<PathBuf>,
    /// Optional coupled contract path+source, carried through from
    /// `DispatchArgs.contract_provenance` for pipeline-created dispatches.
    /// `None` for raw/direct dispatch — composition is unchanged in that case.
    pub contract_provenance: Option<ContractProvenance>,
}

impl SpawnConfig {
    pub fn generic(
        executor: &str,
        executor_args: Vec<String>,
        spec: &str,
        workdir: &Path,
        timeout_secs: u64,
        actual_model: &str,
        invocation_id: &str,
        log_dir: PathBuf,
    ) -> Self {
        Self {
            executor: executor.to_owned(),
            executor_args,
            spec: spec.to_owned(),
            workdir: workdir.to_path_buf(),
            timeout_secs,
            task_id: invocation_id.to_owned(),
            phase: "generic".to_owned(),
            actual_model: actual_model.to_owned(),
            log_dir,
            receipt_path: None,
            contract_provenance: None,
        }
    }

    /// Convenience: resolve the default log dir relative to `workdir`.
    pub fn default_log_dir(workdir: &Path) -> PathBuf {
        workdir
            .join(PIPELINE_ROOT)
            .join(gal_foundation::time::utc_date_compact())
            .join("test-direct")
    }
}

pub fn spawn_generic_executor(
    cfg: &SpawnConfig,
    context: &AttemptContext,
) -> Result<GenericOutcome, DispatchError> {
    let journal_path = cfg.log_dir.join("terminal.json");
    std::fs::create_dir_all(&cfg.log_dir).map_err(DispatchError::LogDirCreate)?;
    let identity = match &context.invocation {
        InvocationKind::Generic { invocation_id } if !invocation_id.is_empty() => {
            invocation_id.clone()
        }
        _ => cfg.task_id.clone(),
    };
    let journal = serde_json::json!({
        "schema_version": 1, "identity": identity, "context": "generic",
        "route_digest": context.route_digest, "provider_started": false,
        "terminal_state": "started", "log_error": null,
        "stdout_stored_bytes": 0, "stdout_discarded_bytes": 0,
        "stderr_stored_bytes": 0, "stderr_discarded_bytes": 0,
        "timestamp": utc_now_iso8601()
    });
    let bytes = serde_json::to_vec(&journal).unwrap_or_default();
    if bytes.len() > 4096 {
        return Err(DispatchError::LogWrite(std::io::Error::other(
            "journal exceeds bound",
        )));
    }
    std::fs::write(&journal_path, bytes).map_err(DispatchError::LogWrite)?;
    let (mut result, _, stdout_discarded, stderr_discarded) =
        spawn_executor_with_availability_and_counts(cfg, Some(context), None)?;
    let stdout_path = cfg.log_dir.join("stdout.log");
    let stderr_path = cfg.log_dir.join("stderr.log");
    let stdout = summarize_stream(&result.stdout, &stdout_path, stdout_discarded)?;
    let stderr = summarize_stream(&result.stderr, &stderr_path, stderr_discarded)?;
    let mut evidence_write_failed = false;
    let mut log_error = None;
    for (summary, value) in [(&stdout, &result.stdout), (&stderr, &result.stderr)] {
        if let Err(error) = write_bounded_stream(summary, value) {
            evidence_write_failed = true;
            log_error.get_or_insert_with(|| error.to_string());
        }
    }
    let terminal = serde_json::json!({
        "schema_version": 1, "identity": identity, "context": "generic",
        "route_digest": context.route_digest, "provider_started": true,
        "terminal_state": if evidence_write_failed { "evidence-write-failed" } else { result.terminal_state.as_str() },
        "log_error": log_error,
        "stdout_stored_bytes": stdout.stored_bytes, "stdout_discarded_bytes": stdout.discarded_bytes,
        "stderr_stored_bytes": stderr.stored_bytes, "stderr_discarded_bytes": stderr.discarded_bytes,
        "timestamp": utc_now_iso8601()
    });
    let terminal_bytes = serde_json::to_vec(&terminal).unwrap_or_default();
    let emergency_stderr = if let Err(error) = std::fs::write(&journal_path, terminal_bytes) {
        let mut emergency = format!(
            "evidence-persistence-lost\nidentity: {identity}\nroute_digest: {}\nprovider_started: true\none_shot_consumed: true\n{error}",
            context.route_digest.as_deref().unwrap_or("none")
        );
        if emergency.len() > 8192 {
            let mut end = 8192;
            while !emergency.is_char_boundary(end) {
                end -= 1;
            }
            emergency.truncate(end);
        }
        Some(emergency)
    } else {
        None
    };
    if evidence_write_failed || emergency_stderr.is_some() {
        result.terminal_state = TerminalState::DisconnectedPartial;
    }
    Ok(GenericOutcome {
        result,
        stdout,
        stderr,
        journal_path,
        evidence_write_failed: evidence_write_failed || emergency_stderr.is_some(),
        emergency_stderr,
    })
}

fn summarize_stream(
    value: &str,
    path: &Path,
    discarded_bytes: u64,
) -> Result<BoundedStreamSummary, DispatchError> {
    const MAX: usize = 16 * 1024 * 1024;
    const TAIL: usize = 1024 * 1024;
    let drained = drain_usage_stream(value.as_bytes(), MAX);
    let stored = drained.retained.as_slice();
    let discarded = discarded_bytes;
    Ok(BoundedStreamSummary {
        log_path: path.to_path_buf(),
        stored_bytes: stored.len() as u64,
        stored_sha256: format!("{:x}", Sha256::digest(stored)),
        discarded_bytes: discarded as u64,
        truncated: discarded > 0,
        tail: stored[stored.len().saturating_sub(TAIL)..].to_vec(),
    })
}

fn write_bounded_stream(summary: &BoundedStreamSummary, value: &str) -> Result<(), DispatchError> {
    let mut file = std::fs::File::create(&summary.log_path).map_err(DispatchError::LogWrite)?;
    file.write_all(&value.as_bytes()[..summary.stored_bytes as usize])
        .map_err(DispatchError::LogWrite)?;
    if summary.truncated {
        write!(
            file,
            "\n[gal: truncated, {} bytes discarded]\n",
            summary.discarded_bytes
        )
        .map_err(DispatchError::LogWrite)?;
    }
    Ok(())
}

#[derive(Debug)]
pub struct DispatchResult {
    pub terminal_state: TerminalState,
    pub log_path: PathBuf,
    /// Provider-native session/job id extracted from stdout (if any).
    pub session_id: Option<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    /// Native usage read from the attempt output, with the status it was read under.
    pub usage: DispatchUsage,
    /// Quota of the account the attempt ran under, read at this return.
    pub quota: DispatchQuota,
}

/// Whether the captured output of an attempt is complete enough to trust its usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageCollection {
    /// The executor exited on its own, so its output is complete.
    Complete,
    /// The process was killed or lost before it exited, so the output may stop early.
    Partial { reason: String },
    /// No process was launched, so no native output exists.
    NotAttempted,
}

/// Native usage of one attempt together with the collection status it was read under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchUsage {
    pub native: NativeUsage,
    pub collection: UsageCollection,
    pub completeness: String,
    pub reasons: Vec<String>,
    pub stdout_source: Option<StreamDiagnostics>,
    pub stderr_source: Option<StreamDiagnostics>,
    /// Digest of the executor, its usage source version, and the output it was read from.
    ///
    /// It does not depend on the transport, so a local copy and an SSH return copy of the same
    /// output share it. `None` when no process was launched.
    pub evidence_id: Option<String>,
    /// Monotonic time from the attempt start to output collection. `None` when not launched.
    pub elapsed: Option<Duration>,
}

impl DispatchUsage {
    /// Usage for an attempt that never launched a process.
    pub fn not_attempted() -> Self {
        Self {
            native: NativeUsage::unsupported("process was not launched"),
            collection: UsageCollection::NotAttempted,
            completeness: "not-attempted".into(),
            reasons: Vec::new(),
            stdout_source: None,
            stderr_source: None,
            evidence_id: None,
            elapsed: None,
        }
    }
}

/// Quota read for one dispatch return.
///
/// A launched attempt always yields observations, and each one is either a value or an explicit
/// gap. An attempt that never launched reads no account, so it reports `NotAttempted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchQuota {
    /// No process was launched, so no account was read.
    NotAttempted,
    /// The return names no account that this process can read, so the scope stays unknown.
    UnknownScope { reason: String },
    /// Passive observations from the attempt output, followed by this return's control query.
    Collected { observations: Vec<QuotaObservation> },
}

/// Two copies of one evidence ID carry different native usage, so neither can be trusted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UsageCopyError {
    #[error("usage copies share evidence id {0} but disagree on native usage")]
    Conflict(String),
}

/// Keeps one copy per evidence ID, so a local copy and a remote copy of one output count once.
///
/// Copies without an evidence ID carry no launched attempt and are dropped. Two copies with
/// the same ID and different native usage fail the whole set rather than picking one.
pub fn dedupe_usage_copies(
    copies: Vec<DispatchUsage>,
) -> Result<Vec<DispatchUsage>, UsageCopyError> {
    let mut kept: Vec<DispatchUsage> = Vec::new();
    for copy in copies {
        let Some(id) = copy.evidence_id.clone() else {
            continue;
        };
        match kept
            .iter()
            .position(|kept_copy| kept_copy.evidence_id.as_deref() == Some(id.as_str()))
        {
            Some(index) if kept[index].native != copy.native => {
                return Err(UsageCopyError::Conflict(id));
            }
            Some(_) => {}
            None => kept.push(copy),
        }
    }
    Ok(kept)
}

/// Digest that names one attempt's usage source, independent of where the copy was read.
fn usage_evidence_id(executor: &str, source: &str, stdout: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(executor.as_bytes());
    hasher.update([0]);
    hasher.update(source.as_bytes());
    hasher.update([0]);
    hasher.update(stdout.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Reads native usage from the final attempt output, including partial output.
///
/// The adapter applies its own size bound, so the response text never limits what is parsed.
fn collect_dispatch_usage(
    executor: &str,
    stdout: &str,
    partial: Option<String>,
    elapsed: Duration,
) -> DispatchUsage {
    let native = match executors::get_adapter(executor) {
        Some(adapter) => adapter.extract_native_usage(stdout),
        None => NativeUsage::unsupported("executor has no native usage adapter"),
    };
    let collection = match partial {
        None => UsageCollection::Complete,
        Some(reason) => UsageCollection::Partial { reason },
    };
    let source = match &native.capability {
        executors::UsageCapability::Mapped { source_version } => *source_version,
        executors::UsageCapability::Unsupported { .. } => "unsupported",
    };
    DispatchUsage {
        native,
        collection,
        completeness: "complete".into(),
        reasons: Vec::new(),
        stdout_source: None,
        stderr_source: None,
        evidence_id: Some(usage_evidence_id(executor, source, stdout)),
        elapsed: Some(elapsed),
    }
}

/// Reads the quota of the account this attempt ran under, at this return and nowhere earlier.
///
/// The passive source comes from output the attempt already produced. The control query runs
/// the resolved executable in the attempt's working directory, so it reads the same account.
/// An executor without an adapter, such as the local SSH transport of a remote dispatch, has no
/// account that this process can read, so its scope stays unknown.
fn collect_dispatch_quota(
    executor: &str,
    stdout: &str,
    launch: &Path,
    workdir: &Path,
) -> DispatchQuota {
    let Some(adapter) = executors::get_adapter(executor) else {
        return DispatchQuota::UnknownScope {
            reason: "executor has no quota adapter; no account was read".to_owned(),
        };
    };
    let collected_at_unix_ms = unix_now_ms();
    let mut query = build_command(launch, &[]);
    query.current_dir(workdir);
    let mut observations = adapter.extract_passive_quota(stdout, collected_at_unix_ms);
    observations.extend(adapter.query_quota(query, collected_at_unix_ms));
    DispatchQuota::Collected { observations }
}

/// Argv for one local attempt. A Claude CLI at the tested version runs `stream-json --verbose`,
/// so its passive quota events reach the output. The version comes from the same resolved
/// executable that launches the attempt. A failed or unsupported probe keeps the original argv.
fn attempt_argv(executor: &str, launch: &Path, args: &[String]) -> Vec<String> {
    let mut argv = args.to_vec();
    if executor == "claude" && claude_version_supports_stream_json(launch) {
        executors::claude::enable_stream_json(&mut argv);
    }
    argv
}

/// Longest wait for `claude --version` before the probe kills it and reads the version as unsupported.
const CLAUDE_VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads `claude --version` from the resolved executable. Any failure, including a probe that
/// outlives its timeout, reads as unsupported.
fn claude_version_supports_stream_json(launch: &Path) -> bool {
    let Ok(mut child) = build_command(launch, &["--version".to_owned()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + CLAUDE_VERSION_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
    let mut stdout = String::new();
    let read = child
        .stdout
        .take()
        .map_or(Ok(0), |mut pipe| pipe.read_to_string(&mut stdout));
    read.is_ok() && executors::claude::supports_stream_json(&stdout)
}

/// Wall-clock time in Unix milliseconds, used only to stamp when a quota read happened.
fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[derive(Debug, Error)]
pub enum DispatchError {
    #[error("log directory could not be created: {0}")]
    LogDirCreate(std::io::Error),
    #[error("log file could not be written: {0}")]
    LogWrite(std::io::Error),
    #[error("receipt could not be prepared: {0}")]
    ReceiptPrepare(String),
    #[error("receipt lease cleanup failed: {0}")]
    ReceiptCleanup(String),
    #[error("receipt preparation and lease cleanup failed: {0}")]
    ReceiptPrepareCleanup(String),
    #[error("lease owner token does not match")]
    LeaseOwnerMismatch,
    #[error("lease is missing")]
    LeaseMissing,
}

/// Spawn the executor, feed the spec via stdin, enforce the timeout, and write
/// a durable executor log. Returns a `DispatchResult` — never panics.
pub fn spawn_executor(cfg: &SpawnConfig) -> Result<DispatchResult, DispatchError> {
    spawn_executor_with_context(cfg, None).map(|(result, _evidence)| result)
}

pub fn spawn_executor_with_context(
    cfg: &SpawnConfig,
    context: Option<&AttemptContext>,
) -> Result<(DispatchResult, AttemptEvidence), DispatchError> {
    spawn_executor_with_availability(cfg, context, None)
}

fn spawn_executor_with_availability(
    cfg: &SpawnConfig,
    context: Option<&AttemptContext>,
    availability_override: Option<crate::availability::Availability>,
) -> Result<(DispatchResult, AttemptEvidence), DispatchError> {
    spawn_executor_with_availability_and_counts(cfg, context, availability_override)
        .map(|(result, evidence, _, _)| (result, evidence))
}

fn spawn_executor_with_availability_and_counts(
    cfg: &SpawnConfig,
    context: Option<&AttemptContext>,
    availability_override: Option<crate::availability::Availability>,
) -> Result<(DispatchResult, AttemptEvidence, u64, u64), DispatchError> {
    let start = Instant::now();
    let start_ts = utc_now_iso8601();
    let is_generic_invocation =
        context.is_some_and(|context| matches!(context.invocation, InvocationKind::Generic { .. }));

    // Receipt preparation can fail closed (for example on a competing lease or
    // a link-mediated explicit path). Complete it before allocating an attempt
    // log so a pre-spawn preparation failure cannot strand a `started` marker.
    // The returned guard holds the per-receipt lease through verification.
    let owner = context
        .and_then(|c| c.attempt_token.as_deref())
        .unwrap_or("legacy");
    let mut prepared_receipt = prepare_receipt_with_owner(cfg, owner)?;
    let availability =
        availability_override.unwrap_or_else(|| resolve_executor_availability(&cfg.executor));
    let attempt_token = context
        .and_then(|c| c.attempt_token.clone())
        .unwrap_or_else(|| {
            format!(
                "{:016x}-{:016x}",
                start.elapsed().as_nanos(),
                ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed)
            )
        });
    let mut evidence = AttemptEvidence {
        provider_started: Some(false),
        availability: availability.clone(),
        receipt_snapshot: None,
        cleanup: CleanupDisposition::Unknown,
        evidence_contract: context.map_or(EvidenceContract::V1, |c| c.evidence_contract),
        attempt_id: Some(attempt_token.clone()),
        prompt_sha256: context
            .and_then(|c| c.canonical_prompt.as_ref())
            .and_then(|p| std::fs::read(p).ok())
            .map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        spec_sha256: Some(format!("{:x}", Sha256::digest(cfg.spec.as_bytes()))),
        commit: Some(git_head_full(&cfg.workdir)),
        process: None,
        ownership: OwnershipVerdict::Unknown,
        provider_session: None,
        worktree_observation: None,
    };
    let dispatch_diff_sha256 = working_tree_diff_sha256(&cfg.workdir);
    let snapshot_limit = receipt_snapshot_limit()?;
    if let Some(prepared) = prepared_receipt.as_ref() {
        reject_oversized_existing_receipt(prepared, snapshot_limit)?;
        evidence.receipt_snapshot = validated_receipt_snapshot(prepared, snapshot_limit)?;
    }

    // ── Allocate a collision-safe unique attempt path and durably write the
    // `started` marker BEFORE any availability check or process spawn. Marker
    // write failure prevents spawn — the `?` returns before the child is ever
    // launched. Every branch below reuses this same `log_path` so the eventual
    // terminal state is a rewrite of this attempt, not a second file.
    let workdir_status = if is_generic_invocation {
        None
    } else if cfg.phase == "implement" {
        worktree_status_snapshot_with_paths(&cfg.workdir)
    } else {
        worktree_status_snapshot(&cfg.workdir).map(|snapshot| (snapshot, Vec::new()))
    };
    let workdir_before_snap = workdir_status
        .as_ref()
        .map(|(snapshot, _)| snapshot.clone());
    let workdir_dirty_at_dispatch_header = if cfg.phase == "implement" {
        let value = match workdir_status.as_ref() {
            None => "unavailable".to_owned(),
            Some((_, dirty_paths)) => {
                let json = serde_json::to_string(&dirty_paths).unwrap_or_else(|_| "[]".into());
                if json.len() > 4096 {
                    "truncated".to_owned()
                } else {
                    json
                }
            }
        };
        format!("workdir_dirty_at_dispatch: {value}\n")
    } else {
        String::new()
    };
    let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
    if let Err(log_error) = write_started_marker_with_contract(
        &log_path,
        cfg,
        &start_ts,
        &attempt_token,
        evidence.evidence_contract,
        evidence.prompt_sha256.as_deref(),
        dispatch_diff_sha256.as_deref(),
        context.and_then(|c| c.canonical_prompt.as_deref()),
    ) {
        if let Some(prepared) = prepared_receipt.as_mut() {
            if let Err(cleanup_error) = prepared.release_checked() {
                return Err(DispatchError::ReceiptCleanup(format!(
                    "{cleanup_error}; primary started-marker failure: {log_error}"
                )));
            }
        }
        return Err(log_error);
    }
    if !workdir_dirty_at_dispatch_header.is_empty() {
        insert_log_header_before_terminal_state(&log_path, &workdir_dirty_at_dispatch_header)?;
    }
    if let Some(digest) = context.and_then(|c| c.route_digest.as_deref()) {
        insert_log_header_before_terminal_state(
            &log_path,
            &format!("route_digest:    {}\n", sanitize_header_value(digest)),
        )?;
    }
    eprintln!(
        "dispatch attempt={} log={}",
        attempt_token,
        log_path.display()
    );

    if !availability.permits_attempt() {
        let duration_ms = start.elapsed().as_millis() as u64;
        let end_ts = utc_now_iso8601();
        let mut result = DispatchResult {
            terminal_state: TerminalState::Unavailable,
            log_path: log_path.clone(),
            session_id: None,
            exit_code: None,
            duration_ms,
            stdout: String::new(),
            stderr: format!(
                "executor '{}' cannot be launched: {}",
                cfg.executor,
                availability_summary(&availability)
            ),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };
        let cleanup_error = release_receipt_into_result(&mut prepared_receipt, &mut result);
        write_log_with_cleanup_provenance(
            &log_path,
            cfg,
            LogTiming {
                start_ts: &start_ts,
                end_ts: &end_ts,
                duration_ms,
                attempt_token: &attempt_token,
            },
            &result,
            cleanup_error.as_deref(),
        )?;
        if let Some(digest) = context.and_then(|c| c.route_digest.as_deref()) {
            insert_log_header_before_terminal_state(
                &log_path,
                &format!("route_digest:    {}\n", sanitize_header_value(digest)),
            )?;
        }
        if !workdir_dirty_at_dispatch_header.is_empty() {
            insert_log_header_before_terminal_state(&log_path, &workdir_dirty_at_dispatch_header)?;
        }
        evidence.cleanup = if cleanup_error.is_some() {
            CleanupDisposition::Unknown
        } else {
            CleanupDisposition::Confirmed
        };
        return Ok((result, evidence, 0, 0));
    }

    let compare_test_audit_workdir =
        context.is_some() && matches!(cfg.phase.as_str(), "test" | "audit");
    let workdir_before_sampled_at = compare_test_audit_workdir.then(utc_now_iso8601);
    let workdir_before_changes = if compare_test_audit_workdir {
        Some(crate::run::worktree_change_set(
            &cfg.workdir,
            context.and_then(|context| context.canonical_prompt.as_deref()),
        ))
    } else {
        None
    };
    let workdir_before_digest = if cfg.phase == "implement" {
        worktree_diff_digest(&cfg.workdir, workdir_before_snap.as_deref())
    } else {
        None
    };
    let sibling_before_snaps: Vec<(PathBuf, Option<String>)> = if is_generic_invocation {
        Vec::new()
    } else {
        other_worktree_paths(&cfg.workdir)
            .iter()
            .map(|path| (path.clone(), worktree_status_snapshot(path)))
            .collect()
    };

    // `build_command` resolves Windows script shims (.cmd/.bat/.ps1) that
    // CreateProcess cannot launch directly (e.g. npm-installed `codex.cmd`).
    // `spawn_contained` places the child in a kill-on-close Job Object
    // (Windows) or a dedicated process group (Unix) before it ever executes.
    let launch_path = match &availability {
        crate::availability::Availability::Available { path, .. } => path,
        _ => unreachable!("blocked availability returned before command construction"),
    };
    let argv = attempt_argv(&cfg.executor, launch_path, &cfg.executor_args);
    let mut command = build_command(launch_path, &argv);
    if cfg.phase == "test"
        && cfg.executor != "ssh"
        && context.is_some_and(|context| {
            matches!(context.invocation, InvocationKind::Pipeline)
                && context.canonical_prompt.is_some()
        })
    {
        if let Some(prompt) = context.and_then(|context| context.canonical_prompt.as_deref()) {
            apply_routed_cargo_target_dir(&mut command, &cfg.workdir, prompt);
        }
    }
    command
        .current_dir(&cfg.workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, primary_termination) = match spawn_contained(&mut command) {
        Ok(c) => c,
        Err(e) => {
            // Availability already resolved the package. A launcher or
            // interpreter failure is an execution failure, not package absence.
            let duration_ms = start.elapsed().as_millis() as u64;
            let end_ts = utc_now_iso8601();
            let mut result = DispatchResult {
                terminal_state: TerminalState::DisconnectedPartial,
                log_path: log_path.clone(),
                session_id: None,
                exit_code: None,
                duration_ms,
                stdout: String::new(),
                stderr: format!("spawn failed: {e}"),
                usage: DispatchUsage::not_attempted(),
                quota: DispatchQuota::NotAttempted,
            };
            let cleanup_error = release_receipt_into_result(&mut prepared_receipt, &mut result);
            write_log_with_cleanup_provenance(
                &log_path,
                cfg,
                LogTiming {
                    start_ts: &start_ts,
                    end_ts: &end_ts,
                    duration_ms,
                    attempt_token: &attempt_token,
                },
                &result,
                cleanup_error.as_deref(),
            )?;
            if !workdir_dirty_at_dispatch_header.is_empty() {
                insert_log_header_before_terminal_state(
                    &log_path,
                    &workdir_dirty_at_dispatch_header,
                )?;
            }
            evidence.cleanup = if cleanup_error.is_some() {
                CleanupDisposition::Unknown
            } else {
                CleanupDisposition::Confirmed
            };
            return Ok((result, evidence, 0, 0));
        }
    };
    let process = ProcessBirthIdentity {
        pid: child.id(),
        birth: process_birth_identity(child.id()),
    };
    evidence.process = Some(process.clone());
    evidence.ownership = if process.birth.is_some() {
        OwnershipVerdict::Owned
    } else {
        OwnershipVerdict::Unknown
    };
    evidence.provider_started = Some(true);

    let child_pid = child.id();
    let timeout = Duration::from_secs(cfg.timeout_secs);
    let spec_bytes = cfg.spec.len();

    // Started BEFORE spec delivery: a child that writes output before or
    // without ever reading stdin must never be starved of drain capacity by
    // a stdin write that hasn't happened yet.
    // `wait_with_output` would lose partial output on a timeout kill, so we read
    // the pipes incrementally. `saw_output` flips on the first byte from either
    // stream — at a timeout this records only whether any output byte was
    // observed before the kill, not a cause.
    use std::io::Read;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    let saw_output = Arc::new(AtomicBool::new(false));
    let out_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let out_discarded = Arc::new(AtomicU64::new(0));
    let err_discarded = Arc::new(AtomicU64::new(0));
    let out_usage = Arc::new(Mutex::new(None::<UsageStreamDrain>));
    let err_usage = Arc::new(Mutex::new(None::<UsageStreamDrain>));
    let drain = |mut pipe: Option<Box<dyn Read + Send>>,
                 buf: Arc<Mutex<Vec<u8>>>,
                 discarded: Arc<AtomicU64>,
                 flag: Arc<AtomicBool>,
                 usage: Arc<Mutex<Option<UsageStreamDrain>>>,
                 bounded: bool| {
        std::thread::spawn(move || {
            let mut scanner = UsageStreamScanner::new(16 * 1024 * 1024);
            if let Some(ref mut p) = pipe {
                let mut chunk = [0u8; 4096];
                loop {
                    let n = match p.read(&mut chunk) {
                        Ok(n) => n,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => {
                            scanner.issue("partial", "stream-read-error");
                            scanner.result.read_error = Some(error.to_string());
                            break;
                        }
                    };
                    if n == 0 {
                        break;
                    }
                    scanner.push(&chunk[..n]);
                    flag.store(true, Ordering::SeqCst);
                    if let Ok(mut b) = buf.lock() {
                        let cap = if bounded {
                            16 * 1024 * 1024
                        } else {
                            usize::MAX
                        };
                        let stored = n.min(cap.saturating_sub(b.len()));
                        b.extend_from_slice(&chunk[..stored]);
                        if stored < n {
                            discarded.fetch_add((n - stored) as u64, Ordering::Relaxed);
                        }
                    }
                }
            }
            if let Ok(mut result) = usage.lock() {
                *result = Some(scanner.finish());
            }
        })
    };
    let stdout_pipe: Option<Box<dyn Read + Send>> = child
        .stdout
        .take()
        .map(|s| Box::new(s) as Box<dyn Read + Send>);
    let stderr_pipe: Option<Box<dyn Read + Send>> = child
        .stderr
        .take()
        .map(|s| Box::new(s) as Box<dyn Read + Send>);
    let h_out = drain(
        stdout_pipe,
        Arc::clone(&out_buf),
        Arc::clone(&out_discarded),
        Arc::clone(&saw_output),
        Arc::clone(&out_usage),
        is_generic_invocation,
    );
    let h_err = drain(
        stderr_pipe,
        Arc::clone(&err_buf),
        Arc::clone(&err_discarded),
        Arc::clone(&saw_output),
        Arc::clone(&err_usage),
        is_generic_invocation,
    );

    // A large spec can fill the OS pipe buffer before a child that buffers
    // its own output first (or never reads stdin at all) drains it — a
    // synchronous `write_all` here would then block the timeout clock
    // itself. The writer runs independently and reports its own outcome over
    // a one-shot channel; nothing on the main path ever joins it before
    // timeout cleanup completes (see the timeout branch below).
    let (stdin_tx, stdin_rx) = mpsc::channel::<StdinDelivery>();
    let spec_data = cfg.spec.clone().into_bytes();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let result = stdin.write_all(&spec_data);
            let _ = stdin_tx.send(if result.is_ok() {
                StdinDelivery::Complete
            } else {
                StdinDelivery::Failed
            });
        });
    } else {
        let _ = stdin_tx.send(StdinDelivery::Failed);
    }

    let (tx, rx) = mpsc::channel::<std::io::Result<std::process::ExitStatus>>();
    std::thread::spawn(move || {
        let status = child.wait();
        let _ = tx.send(status);
    });

    let collect = |buf: &Arc<Mutex<Vec<u8>>>| {
        buf.lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    };

    // Set only on paths where the process did not exit on its own. Terminal state is decided
    // by the arms below and is never changed by usage collection.
    let mut usage_partial: Option<String> = None;
    let (terminal_state, exit_code, stdout_str, stderr_str) = match rx.recv_timeout(timeout) {
        Ok(Ok(status)) => {
            let _ = h_out.join();
            let _ = h_err.join();
            let code = status.code();
            let out = collect(&out_buf);
            let mut err = collect(&err_buf);
            let mut state = if status.success() {
                match &prepared_receipt {
                    None => TerminalState::Completed,
                    Some(prepared) => {
                        if prepared.verify() {
                            TerminalState::Completed
                        } else {
                            TerminalState::NoReceipt
                        }
                    }
                }
            } else {
                TerminalState::DisconnectedPartial
            };
            if status.success() {
                let workdir_after_snap = if is_generic_invocation {
                    None
                } else {
                    worktree_status_snapshot(&cfg.workdir)
                };
                let workdir_after_sampled_at = compare_test_audit_workdir.then(utc_now_iso8601);
                let workdir_after_changes = if compare_test_audit_workdir {
                    Some(crate::run::worktree_change_set(
                        &cfg.workdir,
                        context.and_then(|context| context.canonical_prompt.as_deref()),
                    ))
                } else {
                    None
                };
                let workdir_after_digest = if cfg.phase == "implement" {
                    worktree_diff_digest(&cfg.workdir, workdir_after_snap.as_deref())
                } else {
                    None
                };
                let mut changed_siblings = Vec::new();
                let mut unmeasurable_siblings = Vec::new();
                for (path, before_snap) in &sibling_before_snaps {
                    let after_snap = worktree_status_snapshot(path);
                    match (before_snap, &after_snap) {
                        (Some(before), Some(after)) => {
                            if before != after {
                                changed_siblings.push((
                                    path.clone(),
                                    before.clone(),
                                    after.clone(),
                                ));
                            }
                        }
                        _ => {
                            unmeasurable_siblings.push(path.clone());
                        }
                    }
                }

                let assigned_unmeasurable = workdir_before_snap.is_none()
                    || workdir_after_snap.is_none()
                    || (cfg.phase == "implement"
                        && (workdir_before_digest.is_none() || workdir_after_digest.is_none()));

                // Evidence rule: fires if any sibling changed, either assigned-workdir read is unmeasurable,
                // or any sibling snapshot is unmeasurable.
                if !is_generic_invocation
                    && (!changed_siblings.is_empty()
                        || assigned_unmeasurable
                        || !unmeasurable_siblings.is_empty())
                {
                    let mut evidence = String::new();
                    let mut truncated = false;
                    const TRUNCATION_MARKER: &str =
                        "worktree containment evidence: ... truncated (byte budget reached)\n";

                    if assigned_unmeasurable {
                        let workdir_line = format!(
                            "worktree containment evidence: assigned workdir {}: unavailable\n",
                            cfg.workdir.display()
                        );
                        if evidence.len() + workdir_line.len() + TRUNCATION_MARKER.len()
                            <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                        {
                            evidence.push_str(&workdir_line);
                        } else {
                            truncated = true;
                        }
                    } else {
                        let workdir_header = format!(
                            "worktree containment evidence: assigned workdir {}:\n",
                            cfg.workdir.display()
                        );
                        if evidence.len() + workdir_header.len() + TRUNCATION_MARKER.len()
                            <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                        {
                            evidence.push_str(&workdir_header);
                            let (diff_lines, diff_truncated) = snapshot_line_diff(
                                workdir_before_snap.as_deref().unwrap_or(""),
                                workdir_after_snap.as_deref().unwrap_or(""),
                                SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE,
                            );
                            for diff in diff_lines {
                                let line = format!("  {diff}\n");
                                if evidence.len() + line.len() + TRUNCATION_MARKER.len()
                                    > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    truncated = true;
                                    break;
                                }
                                evidence.push_str(&line);
                            }
                            if diff_truncated && !truncated {
                                if evidence.len() + TRUNCATION_MARKER.len()
                                    <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    evidence.push_str(TRUNCATION_MARKER);
                                } else {
                                    truncated = true;
                                }
                            }
                        } else {
                            truncated = true;
                        }
                    }

                    if !truncated {
                        for path in &unmeasurable_siblings {
                            let line = format!(
                                "worktree containment evidence: sibling worktree {}: unmeasurable\n",
                                path.display()
                            );
                            if evidence.len() + line.len() + TRUNCATION_MARKER.len()
                                > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                            {
                                truncated = true;
                                break;
                            }
                            evidence.push_str(&line);
                        }
                    }

                    if !truncated {
                        for (path, before, after) in &changed_siblings {
                            let sibling_header = format!(
                                "worktree containment evidence: sibling worktree {}:\n",
                                path.display()
                            );
                            if evidence.len() + sibling_header.len() + TRUNCATION_MARKER.len()
                                > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                            {
                                truncated = true;
                                break;
                            }
                            evidence.push_str(&sibling_header);

                            let (diff_lines, diff_truncated) = snapshot_line_diff(
                                before,
                                after,
                                SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE,
                            );
                            for diff in diff_lines {
                                let line = format!("  {diff}\n");
                                if evidence.len() + line.len() + TRUNCATION_MARKER.len()
                                    > SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    truncated = true;
                                    break;
                                }
                                evidence.push_str(&line);
                            }
                            if diff_truncated && !truncated {
                                if evidence.len() + TRUNCATION_MARKER.len()
                                    <= SNAPSHOT_EVIDENCE_MAX_TOTAL_BYTES
                                {
                                    evidence.push_str(TRUNCATION_MARKER);
                                } else {
                                    truncated = true;
                                }
                            }
                            if truncated {
                                break;
                            }
                        }
                    }

                    if truncated {
                        evidence.push_str(TRUNCATION_MARKER);
                    }

                    if !err.is_empty() && !err.ends_with('\n') {
                        err.push('\n');
                    }
                    err.push_str(&evidence);
                }

                let workdir_unchanged = match (
                    &workdir_before_snap,
                    &workdir_after_snap,
                    &workdir_before_digest,
                    &workdir_after_digest,
                ) {
                    (Some(before_snap), Some(after_snap), Some(before_dig), Some(after_dig)) => {
                        before_snap == after_snap && before_dig == after_dig
                    }
                    _ => false,
                };
                if workdir_unchanged
                    && state == TerminalState::Completed
                    && cfg.phase == "implement"
                {
                    state = TerminalState::NoWriteback;
                }
                if state == TerminalState::Completed && compare_test_audit_workdir {
                    let receipt_is_valid = prepared_receipt.as_ref().is_some_and(|prepared| {
                        validated_receipt_snapshot(prepared, snapshot_limit)
                            .ok()
                            .flatten()
                            .is_some()
                    });
                    if receipt_is_valid {
                        let sampled_before = workdir_before_sampled_at
                            .clone()
                            .unwrap_or_else(utc_now_iso8601);
                        let sampled_after = workdir_after_sampled_at
                            .clone()
                            .unwrap_or_else(utc_now_iso8601);
                        let before = workdir_before_changes.as_ref().and_then(Option::as_ref);
                        let after = workdir_after_changes.as_ref().and_then(Option::as_ref);
                        let (status, before_paths_sha256, after_paths_sha256, changed_paths) =
                            match (before, after) {
                                (Some(before), Some(after)) => {
                                    let before_json =
                                        serde_json::to_vec(&before.iter().collect::<Vec<_>>())
                                            .unwrap_or_default();
                                    let after_json =
                                        serde_json::to_vec(&after.iter().collect::<Vec<_>>())
                                            .unwrap_or_default();
                                    let changed = before
                                        .symmetric_difference(after)
                                        .cloned()
                                        .collect::<Vec<_>>();
                                    if changed.is_empty() {
                                        (
                                            WorktreeObservationStatus::Unchanged,
                                            Some(format!("{:x}", Sha256::digest(before_json))),
                                            Some(format!("{:x}", Sha256::digest(after_json))),
                                            None,
                                        )
                                    } else {
                                        (
                                            WorktreeObservationStatus::ObservedChange,
                                            Some(format!("{:x}", Sha256::digest(before_json))),
                                            Some(format!("{:x}", Sha256::digest(after_json))),
                                            Some(changed),
                                        )
                                    }
                                }
                                _ => (WorktreeObservationStatus::Unavailable, None, None, None),
                            };
                        evidence.worktree_observation = Some(WorktreeObservation {
                            status,
                            sampled_before,
                            sampled_after,
                            before_paths_sha256,
                            after_paths_sha256,
                            changed_paths,
                        });
                    }
                    let change_evidence = match (
                        workdir_before_changes.as_ref().and_then(Option::as_ref),
                        workdir_after_changes.as_ref().and_then(Option::as_ref),
                    ) {
                        (Some(before), Some(after)) if before == after => None,
                        (Some(before), Some(after)) => {
                            let changed: std::collections::BTreeSet<_> =
                                before.symmetric_difference(after).collect();
                            Some(
                                changed
                                    .into_iter()
                                    .map(|path| path.as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )
                        }
                        _ => Some("unavailable".to_owned()),
                    };
                    if let Some(changed) = change_evidence {
                        state = TerminalState::WorkdirChanged;
                        if !err.is_empty() && !err.ends_with('\n') {
                            err.push('\n');
                        }
                        err.push_str("workdir-changed paths:\n");
                        if changed.is_empty() {
                            err.push_str("unavailable\n");
                        } else {
                            err.push_str(&changed);
                            err.push('\n');
                        }
                        if cfg.phase == "test" {
                            if let Some(prompt) = context
                                .filter(|c| matches!(c.invocation, InvocationKind::Pipeline))
                                .and_then(|c| c.canonical_prompt.as_deref())
                            {
                                if let Some(filename) = prompt.file_name().and_then(|s| s.to_str())
                                {
                                    let slug = filename
                                        .strip_suffix(".prompt.md")
                                        .or_else(|| filename.strip_suffix(".md"))
                                        .unwrap_or(filename);
                                    let safe = |s: &str| {
                                        !s.is_empty()
                                            && s != "."
                                            && s != ".."
                                            && !s
                                                .chars()
                                                .any(|c| c == '/' || c == '\\' || c.is_control())
                                    };
                                    if safe(slug) && safe(&cfg.task_id) {
                                        err.push_str(&format!(
                                            "suggested probe path: .dev/pipeline/{slug}/{}/red-proof/\n",
                                            cfg.task_id
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            (state, code, out, err)
        }
        Ok(Err(e)) => {
            retain_receipt_lease(&mut prepared_receipt);
            usage_partial = Some("wait failed before the process exited".to_owned());
            (
                TerminalState::DisconnectedPartial,
                None,
                collect(&out_buf),
                format!("wait error: {e}"),
            )
        }
        Err(_timeout) => {
            // Bounded timeout cleanup: fire primary termination (Windows Job
            // Object / Unix process-group kill from spawn-time containment),
            // then wait only
            // through fixed grace periods on the existing wait channel — never
            // indefinitely. Drains are joined only after exit is confirmed;
            // if cleanup cannot be confirmed even after the Windows-only
            // `taskkill /F /T` fallback, return `DisconnectedPartial` with
            // `cleanup-unconfirmed` and leave the drain threads unjoined
            // rather than risk blocking on a child that never truly exited.
            primary_termination.terminate(child_pid);
            let confirmed = match rx.recv_timeout(CLEANUP_GRACE_PERIOD) {
                Ok(Ok(_)) => true,
                Ok(Err(_)) => false,
                Err(_) => {
                    #[cfg(target_os = "windows")]
                    {
                        kill_process_tree(child_pid); // taskkill /F /T fallback
                        matches!(rx.recv_timeout(CLEANUP_GRACE_PERIOD), Ok(Ok(_)))
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        false
                    }
                }
            };

            // Non-blocking: the writer either already reported back (child
            // exit typically breaks its pipe promptly) or hasn't yet — either
            // way we never wait for it here, per the nonblocking-delivery
            // contract (timeout cleanup never joins/waits on the writer).
            let stdin_delivery = stdin_rx.try_recv().unwrap_or(StdinDelivery::Pending);

            if confirmed {
                let _ = h_out.join();
                let _ = h_err.join();
                let saw = saw_output.load(Ordering::SeqCst);
                // Observation-only: state what was actually seen (output
                // bytes, stdin-delivery status, spec size) and nothing else —
                // never infer a cause (e.g. an interactive prompt or a hang)
                // the evidence available here cannot actually establish.
                let output_observation = if saw {
                    "output observed before kill"
                } else {
                    "no output observed before kill"
                };
                let reason = format!(
                    "killed after {}s timeout; {output_observation}; stdin_delivery={}; spec_bytes={spec_bytes}",
                    cfg.timeout_secs,
                    stdin_delivery.as_str()
                );
                usage_partial = Some(format!("killed after {}s timeout", cfg.timeout_secs));
                (classify_timeout(saw), None, collect(&out_buf), reason)
            } else {
                retain_receipt_lease(&mut prepared_receipt);
                usage_partial = Some("cleanup unconfirmed after timeout".to_owned());
                (
                    TerminalState::DisconnectedPartial,
                    None,
                    collect(&out_buf),
                    format!(
                        "cleanup-unconfirmed: process did not exit after primary termination \
                         and grace-period fallback; stdin_delivery={}; spec_bytes={spec_bytes}",
                        stdin_delivery.as_str()
                    ),
                )
            }
        }
    };

    let (terminal_state, exit_code, stdout_str, stderr_str) =
        (terminal_state, exit_code, stdout_str, stderr_str);
    let duration_ms = start.elapsed().as_millis() as u64;
    let end_ts = utc_now_iso8601();

    let session_id = extract_session_id_generic(&stdout_str);
    evidence.provider_session = session_id
        .as_ref()
        .map(|session_id| ProviderSessionProvenance {
            provider: cfg.executor.clone(),
            session_id: session_id.clone(),
        });
    let captured = out_usage.lock().ok().and_then(|value| value.clone());
    let stderr_captured = err_usage.lock().ok().and_then(|value| value.clone());
    let use_events = (captured.is_some()
        && (out_discarded.load(Ordering::Relaxed) > 0 || stdout_str.len() > 16 * 1024 * 1024))
        || stderr_captured
            .as_ref()
            .is_some_and(|value| !value.usage_events.is_empty());
    let mut event_budget_exceeded = false;
    let usage_text = use_events.then(|| {
        let mut text = String::new();
        for event in captured
            .iter()
            .chain(stderr_captured.iter())
            .flat_map(|value| &value.usage_events)
        {
            if text.len().saturating_add(event.len() + 1) > 16 * 1024 * 1024 {
                event_budget_exceeded = true;
                break;
            }
            text.push_str(event);
            text.push('\n');
        }
        text
    });
    let mut usage = collect_dispatch_usage(
        &cfg.executor,
        usage_text.as_deref().unwrap_or(&stdout_str),
        usage_partial,
        start.elapsed(),
    );
    if let Some(captured) = captured {
        usage.stdout_source = Some(StreamDiagnostics::from(&captured));
        usage.completeness = captured.completeness;
        usage.reasons = captured.reasons;
    }
    if let Some(captured) = stderr_captured {
        usage.stderr_source = Some(StreamDiagnostics::from(&captured));
        if captured.completeness != "complete" {
            usage.completeness = captured.completeness;
            usage.reasons.extend(captured.reasons);
        }
    }
    if event_budget_exceeded {
        usage.completeness = "partial".into();
        usage.reasons.push("event-budget-exceeded".into());
    }
    let quota = collect_dispatch_quota(&cfg.executor, &stdout_str, launch_path, &cfg.workdir);

    let mut result = DispatchResult {
        terminal_state,
        log_path: log_path.clone(),
        session_id,
        exit_code,
        duration_ms,
        stdout: stdout_str,
        stderr: stderr_str,
        usage,
        quota,
    };
    let stdout_discarded = out_discarded.load(Ordering::Relaxed);
    let stderr_discarded = err_discarded.load(Ordering::Relaxed);
    if let Some(prepared) = prepared_receipt.as_ref() {
        evidence.receipt_snapshot = validated_receipt_snapshot(prepared, snapshot_limit)
            .ok()
            .flatten();
        if evidence.receipt_snapshot.is_none() && prepared.verify() {
            result.terminal_state = TerminalState::NoReceipt;
            if !result.stderr.is_empty() {
                result.stderr.push('\n');
            }
            result
                .stderr
                .push_str("receipt snapshot could not be validated within the configured limit");
        }
    }
    let red_proof_scope = context
        .filter(|context| matches!(context.invocation, InvocationKind::Pipeline))
        .and_then(|context| context.canonical_prompt.as_deref())
        .and_then(crate::run::red_proof_scope);
    let mut red_proof_failed = false;
    if cfg.phase == "test" && cfg.executor != "ssh" {
        if let Some(scope) = red_proof_scope {
            let cleanup = if result.stderr.contains("cleanup-unconfirmed")
                || result.stderr.starts_with("wait error:")
            {
                Err(format!("{}: writer state unknown", cfg.workdir.display()))
            } else {
                crate::run::remove_red_proof_worktrees(&cfg.workdir, scope, &cfg.task_id)
                    .map(|_| ())
            };
            if let Err(error) = cleanup {
                let message = format!("red-proof cleanup failed: {error}");
                eprintln!("{message}");
                if !result.stderr.is_empty() {
                    result.stderr.push('\n');
                }
                result.stderr.push_str(&message);
                result.terminal_state = TerminalState::DisconnectedPartial;
                retain_receipt_lease(&mut prepared_receipt);
                red_proof_failed = true;
            }
        }
    }
    let cleanup_error = release_receipt_into_result(&mut prepared_receipt, &mut result);

    // Terminal rewrite of the SAME attempt path allocated before spawn. If this
    // write fails, the file is left holding the `started` marker written above —
    // intentional residue evidencing an unterminated attempt (never panic, never
    // delete).
    let timing = LogTiming {
        start_ts: &start_ts,
        end_ts: &end_ts,
        duration_ms,
        attempt_token: &attempt_token,
    };
    if evidence.evidence_contract == EvidenceContract::V2 {
        let header = format!(
            "{}evidence_contract: v2\nplan_scope: {}\nprompt_sha256: {}\nspec_sha256: {}\ncommit: {}\ndiff_sha256: {}\nreceipt_sha256: {}\n",
            workdir_dirty_at_dispatch_header,
            context
                .and_then(|c| c.canonical_prompt.as_ref())
                .map(|p| sanitize_header_value(&p.to_string_lossy()))
                .or_else(|| cfg
                    .contract_provenance
                    .as_ref()
                    .map(|p| sanitize_header_value(&p.path.to_string_lossy())))
                .unwrap_or_else(|| "unknown".into()),
            evidence.prompt_sha256.as_deref().unwrap_or("unknown"),
            evidence.spec_sha256.as_deref().unwrap_or("unknown"),
            evidence.commit.as_deref().unwrap_or("unknown"),
            dispatch_diff_sha256.as_deref().unwrap_or("unknown"),
            evidence
                .receipt_snapshot
                .as_ref()
                .map(|r| r.sha256.as_str())
                .unwrap_or("none"),
        );
        write_log_with_attempt_and_replace_headers(
            &log_path,
            cfg,
            timing,
            &result,
            &header,
            |tmp, dst| std::fs::rename(tmp, dst),
        )?;
        if let Some(error) = cleanup_error.as_deref() {
            return Err(DispatchError::ReceiptCleanup(format!(
                "{error}; terminal log written with cleanup failure provenance"
            )));
        }
    } else {
        if workdir_dirty_at_dispatch_header.is_empty() {
            write_log_with_cleanup_provenance(
                &log_path,
                cfg,
                timing,
                &result,
                cleanup_error.as_deref(),
            )?;
        } else {
            if let Err(log_error) = write_log_with_attempt_and_replace_headers(
                &log_path,
                cfg,
                timing,
                &result,
                &workdir_dirty_at_dispatch_header,
                |tmp, dst| std::fs::rename(tmp, dst),
            ) {
                if let Some(cleanup_error) = cleanup_error.as_deref() {
                    return Err(DispatchError::ReceiptCleanup(format!(
                        "{cleanup_error}; terminal log write also failed: {log_error}"
                    )));
                }
                return Err(log_error);
            }
            if let Some(error) = cleanup_error.as_deref() {
                return Err(DispatchError::ReceiptCleanup(format!(
                    "{error}; terminal log written with cleanup failure provenance"
                )));
            }
        }
    }
    if let Some(digest) = context.and_then(|c| c.route_digest.as_deref()) {
        insert_log_header_before_terminal_state(
            &log_path,
            &format!("route_digest:    {}\n", sanitize_header_value(digest)),
        )?;
    }
    evidence.cleanup = if red_proof_failed
        || result.stderr.contains("cleanup-unconfirmed")
        || result.stderr.starts_with("wait error:")
    {
        CleanupDisposition::Retained
    } else {
        CleanupDisposition::Confirmed
    };
    Ok((result, evidence, stdout_discarded, stderr_discarded))
}

/// Query git for all other active worktree paths belonging to the repository at
/// `workdir`, excluding `workdir` itself. Returns an empty `Vec` on any failure
/// (e.g. `git` unavailable, `workdir` is not a git repository).
fn other_worktree_paths(workdir: &Path) -> Vec<PathBuf> {
    let canonical_workdir = match workdir.canonicalize() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };

    let output = match Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(workdir)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut other_paths = Vec::new();

    for line in stdout.lines() {
        if let Some(path_str) = line.strip_prefix("worktree ") {
            let path = PathBuf::from(path_str.trim());
            match path.canonicalize() {
                Ok(canonical_path) => {
                    if canonical_path != canonical_workdir {
                        other_paths.push(canonical_path);
                    }
                }
                Err(_) => {
                    other_paths.push(path);
                }
            }
        }
    }

    other_paths
}

/// Capture a porcelain status snapshot for the worktree at `path`.
/// Returns `Some(trimmed stdout)` on success (an empty string means clean),
/// or `None` on any failure (not a git repo, `git` unavailable).
fn worktree_status_snapshot(path: &Path) -> Option<String> {
    Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(path)
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
}

/// Capture the legacy porcelain snapshot and its paths before trimming can
/// remove the first status-column space from the first record.
fn worktree_status_snapshot_with_paths(path: &Path) -> Option<(String, Vec<String>)> {
    Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(path)
        .output()
        .ok()
        .and_then(|output| {
            if !output.status.success() {
                return None;
            }

            let raw = String::from_utf8_lossy(&output.stdout);
            let snapshot = raw.trim().to_string();
            let paths = raw
                .lines()
                .filter_map(|line| line.get(3..))
                .map(|path| path.trim_matches('"').replace('\\', "/"))
                .filter(|path| !path.starts_with(".dev/pipeline/"))
                .collect();
            Some((snapshot, paths))
        })
}

fn insert_log_header_before_terminal_state(path: &Path, header: &str) -> Result<(), DispatchError> {
    let content = std::fs::read_to_string(path).map_err(DispatchError::LogWrite)?;
    let terminal_line = content
        .lines()
        .find(|line| line.starts_with("terminal_state:"))
        .ok_or_else(|| {
            DispatchError::LogWrite(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "dispatch log is missing terminal_state",
            ))
        })?;
    let updated = content.replacen(terminal_line, &format!("{header}{terminal_line}\n"), 1);
    if updated == content {
        return Err(DispatchError::LogWrite(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "dispatch log header could not be inserted",
        )));
    }
    std::fs::write(path, updated).map_err(DispatchError::LogWrite)
}

/// Capture a classification-only content digest of tracked and untracked file changes in `path`.
/// Feeds `git diff HEAD` stdout bytes directly to SHA-256 without decoding, followed by
/// untracked file contents extracted from `snapshot` (`??` lines) using the separator discipline
/// of path bytes, a discriminant byte ([1] for Ok content, [0] for NotFound, [2] for other read error
/// followed by error message bytes), and a terminator [0].
/// Returns `Some(hex_digest)` on success, or `None` on any failure or non-zero exit (unmeasurable).
fn worktree_diff_digest(path: &Path, snapshot: Option<&str>) -> Option<String> {
    let output = Command::new("git")
        .args(["diff", "HEAD"])
        .current_dir(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let mut hasher = Sha256::new();
    hasher.update(&output.stdout);

    if let Some(snap) = snapshot {
        for line in snap.lines() {
            if let Some(rel_path) = line.strip_prefix("?? ") {
                hasher.update(rel_path.as_bytes());
                match std::fs::read(path.join(rel_path)) {
                    Ok(bytes) => {
                        hasher.update([1]);
                        hasher.update(bytes);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        hasher.update([0]);
                    }
                    Err(error) => {
                        hasher.update([2]);
                        hasher.update(error.to_string().as_bytes());
                    }
                }
                hasher.update([0]);
            }
        }
    }

    Some(format!("{:x}", hasher.finalize()))
}

/// Compute line differences between before and after status snapshots.
/// Returns lines only in `before` (prefixed `-`) and lines only in `after` (prefixed `+`),
/// bounded by `max_lines`, along with a boolean indicating if truncation occurred.
fn snapshot_line_diff(before: &str, after: &str, max_lines: usize) -> (Vec<String>, bool) {
    let before_lines: Vec<&str> = before.lines().filter(|l| !l.trim().is_empty()).collect();
    let after_lines: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut diff = Vec::new();

    for line in &before_lines {
        if !after_lines.contains(line) {
            diff.push(format!("-{line}"));
            if diff.len() >= max_lines {
                return (diff, true);
            }
        }
    }

    for line in &after_lines {
        if !before_lines.contains(line) {
            diff.push(format!("+{line}"));
            if diff.len() >= max_lines {
                return (diff, true);
            }
        }
    }

    (diff, false)
}

/// Classify a timeout by whether the executor produced any output before the
/// kill. `TimeoutNoOutput` (zero output) and `TimeoutMidrun` (some output)
/// are compatibility state tokens only — neither implies a cause (an
/// interactive prompt, a hang, or otherwise); the evidence available here is
/// limited to observed output bytes, not the executor's internal state.
fn classify_timeout(saw_output: bool) -> TerminalState {
    if saw_output {
        TerminalState::TimeoutMidrun
    } else {
        TerminalState::TimeoutNoOutput
    }
}

/// Verify that the receipt file exists and is non-empty.
///
/// Returns `true` only when the file exists and has at least one byte. An empty
/// file or a missing file both count as "no receipt".
pub fn verify_receipt(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

/// Resolve and establish the pre-spawn freshness precondition for a receipt.
///
/// A pre-existing `*.receipt.md` file inside `<workdir>/.dev/pipeline/` and
/// outside `<workdir>/.dev/pipeline/.locks/` is dispatcher-managed and may be
/// removed before the child starts. Every other pre-existing path is rejected
/// without deletion.
fn prepare_receipt_with_owner(
    cfg: &SpawnConfig,
    owner: &str,
) -> Result<Option<PreparedReceipt>, DispatchError> {
    let Some(configured) = cfg.receipt_path.as_deref() else {
        return Ok(None);
    };

    prepare_receipt_path_with_owner(&cfg.workdir, configured, owner).map(Some)
}

/// A workdir-resolved receipt protected by an atomic dispatcher-owned lease.
/// Dropping the guard releases the lease; process crashes intentionally leave a
/// stale lease behind so a later attempt fails closed pending operator cleanup.
pub(crate) struct PreparedReceipt {
    path: PathBuf,
    lock_path: PathBuf,
    release_on_drop: bool,
}

impl PreparedReceipt {
    #[allow(dead_code)]
    pub(crate) fn reattach(
        workdir: &Path,
        configured: &Path,
        owner_token: &str,
    ) -> Result<Self, DispatchError> {
        let wd = absolute_lexical(workdir)?;
        let path = if configured.is_absolute() {
            normalize_lexical(configured)
        } else {
            normalize_lexical(&wd.join(configured))
        };
        let lock = normalize_lexical(
            &wd.join(LEASE_ROOT)
                .join(format!("{:016x}.lock", receipt_lock_hash(&path))),
        );
        let body = std::fs::read_to_string(&lock).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DispatchError::LeaseMissing
            } else {
                DispatchError::ReceiptPrepare(e.to_string())
            }
        })?;
        let expected = format!("owner_token={}", sanitize_header_value(owner_token));
        if body.lines().nth(1) != Some(expected.as_str()) {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        Ok(Self {
            path,
            lock_path: lock,
            release_on_drop: false,
        })
    }
}

impl PreparedReceipt {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn verify(&self) -> bool {
        reject_link_components_absolute(&self.path).is_ok()
            && std::fs::metadata(&self.path)
                .map(|metadata| metadata.is_file() && metadata.len() > 0)
                .unwrap_or(false)
    }

    /// Atomically materialize fetched receipt bytes without overwriting a path
    /// that appeared after preparation. Component checks before and after
    /// parent creation reject link/reparse mediation on the control node.
    pub(crate) fn write_fetched(&self, bytes: &[u8]) -> Result<(), DispatchError> {
        if bytes.is_empty() {
            return Err(DispatchError::ReceiptPrepare(
                "refusing to materialize an empty fetched receipt".to_string(),
            ));
        }
        reject_link_components_absolute(&self.path)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                DispatchError::ReceiptPrepare(format!(
                    "failed to create fetched receipt parent '{}': {error}",
                    parent.display()
                ))
            })?;
        }
        reject_link_components_absolute(&self.path)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)
            .map_err(|error| {
                DispatchError::ReceiptPrepare(format!(
                    "failed to atomically create fetched receipt '{}': {error}",
                    self.path.display()
                ))
            })?;
        file.write_all(bytes).map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to write fetched receipt '{}': {error}",
                self.path.display()
            ))
        })?;
        if self.verify() {
            Ok(())
        } else {
            Err(DispatchError::ReceiptPrepare(format!(
                "fetched receipt '{}' failed post-write verification",
                self.path.display()
            )))
        }
    }

    /// Preserve the lease after this guard drops. Used only when process-tree
    /// termination could not be confirmed: releasing would let a later attempt
    /// reuse the path while the old child may still be writing to it.
    pub(crate) fn retain_lease(&mut self) {
        self.release_on_drop = false;
    }

    pub(crate) fn release_checked(&mut self) -> Result<(), DispatchError> {
        if !self.release_on_drop {
            return Ok(());
        }
        self.release_on_drop = false;
        std::fs::remove_file(&self.lock_path).map_err(|error| {
            DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
        })
    }

    pub(crate) fn release_reattached_checked(&mut self) -> Result<(), DispatchError> {
        self.release_on_drop = true;
        self.release_checked()
    }

    pub(crate) fn release_owned_checked(&mut self, owner_token: &str) -> Result<(), DispatchError> {
        self.release_on_drop = false;
        reject_link_components_absolute(&self.lock_path)?;
        let metadata = std::fs::symlink_metadata(&self.lock_path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                DispatchError::LeaseMissing
            } else {
                DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
            }
        })?;
        if metadata_is_link_like(&metadata) || !metadata.is_file() {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        let body = std::fs::read_to_string(&self.lock_path).map_err(|error| {
            DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
        })?;
        let record = exact_lease_record(&body, &["receipt", "owner_token"])?;
        let expected_owner = sanitize_header_value(owner_token);
        if record.get("owner_token") != Some(&expected_owner)
            || !recovery_path_matches(record.get("receipt").map(String::as_str), &self.path)
        {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        std::fs::remove_file(&self.lock_path).map_err(|error| {
            DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
        })
    }

    pub(crate) fn acquire_or_reattach_same_owner(
        configured_workdir: &Path,
        configured: &Path,
        owner_token: &str,
    ) -> Result<(Self, bool), DispatchError> {
        let workdir = absolute_lexical(configured_workdir)?;
        let receipt = if configured.is_absolute() {
            normalize_lexical(configured)
        } else {
            normalize_lexical(&workdir.join(configured))
        };
        let managed_root = normalize_lexical(&workdir.join(PIPELINE_ROOT));
        let lock_root = normalize_lexical(&workdir.join(LEASE_ROOT));

        reject_link_components_absolute(&managed_root)?;
        std::fs::create_dir_all(&lock_root).map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to create receipt lease directory '{}': {error}",
                lock_root.display()
            ))
        })?;
        reject_link_components_absolute(&lock_root)?;
        if receipt.starts_with(&lock_root) {
            return Err(DispatchError::ReceiptPrepare(format!(
                "receipt '{}' targets reserved dispatcher lease directory '{}'",
                receipt.display(),
                lock_root.display()
            )));
        }
        let lock_path = lock_root.join(format!("{:016x}.lock", receipt_lock_hash(&receipt)));
        reject_link_components_absolute(&lock_path)?;
        let expected_owner = sanitize_header_value(owner_token);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut lock_file) => {
                if let Err(error) = writeln!(
                    lock_file,
                    "receipt={}\nowner_token={}",
                    receipt.display(),
                    expected_owner
                ) {
                    drop(lock_file);
                    let _ = std::fs::remove_file(&lock_path);
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "failed to initialize receipt lease '{}': {error}",
                        lock_path.display()
                    )));
                }
                Ok((
                    Self {
                        path: receipt,
                        lock_path,
                        release_on_drop: false,
                    },
                    true,
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                reject_link_components_absolute(&lock_path)?;
                let metadata = std::fs::symlink_metadata(&lock_path)
                    .map_err(|_| DispatchError::LeaseOwnerMismatch)?;
                if metadata_is_link_like(&metadata) || !metadata.is_file() {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                let body = std::fs::read_to_string(&lock_path).map_err(|read_err| {
                    if read_err.kind() == std::io::ErrorKind::NotFound {
                        DispatchError::LeaseMissing
                    } else {
                        DispatchError::ReceiptPrepare(read_err.to_string())
                    }
                })?;
                let record = exact_lease_record(&body, &["receipt", "owner_token"])?;
                if record.get("owner_token") != Some(&expected_owner)
                    || !recovery_path_matches(record.get("receipt").map(String::as_str), &receipt)
                {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                Ok((
                    Self {
                        path: receipt,
                        lock_path,
                        release_on_drop: false,
                    },
                    false,
                ))
            }
            Err(error) => Err(DispatchError::ReceiptPrepare(format!(
                "failed to acquire receipt lease '{}' for '{}': {error}",
                lock_path.display(),
                receipt.display()
            ))),
        }
    }
}

pub(crate) struct AcquiredOrphanLeases {
    pub(crate) prompt: PromptWriterLease,
    pub(crate) prompt_created: bool,
    pub(crate) receipt: PreparedReceipt,
    pub(crate) receipt_created: bool,
    pub(crate) owner_token: String,
}

pub(crate) fn acquire_orphan_host_leases_same_owner(
    workdir: &Path,
    prompt: &Path,
    receipt: &Path,
    owner_token: &str,
) -> Result<AcquiredOrphanLeases, DispatchError> {
    let (mut prompt_lease, prompt_created) = PromptWriterLease::acquire_or_reattach_same_owner(
        workdir,
        prompt,
        Some(receipt),
        owner_token,
    )?;
    let (receipt_lease, receipt_created) =
        match PreparedReceipt::acquire_or_reattach_same_owner(workdir, receipt, owner_token) {
            Ok(pair) => pair,
            Err(error) => {
                if prompt_created {
                    let _ = prompt_lease.release_confirmed();
                }
                return Err(error);
            }
        };
    Ok(AcquiredOrphanLeases {
        prompt: prompt_lease,
        prompt_created,
        receipt: receipt_lease,
        receipt_created,
        owner_token: sanitize_header_value(owner_token),
    })
}

pub(crate) fn receipt_snapshot_limit() -> Result<u64, DispatchError> {
    let Some(home) = dirs::home_dir() else {
        return Err(DispatchError::ReceiptPrepare(
            "receipt snapshot configuration is unreadable".into(),
        ));
    };
    let path = home.join(".gal/config/config.json");
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DEFAULT_RECEIPT_SNAPSHOT_MAX_BYTES);
        }
        Err(_) => {
            return Err(DispatchError::ReceiptPrepare(
                "receipt snapshot configuration is unreadable".into(),
            ));
        }
    };
    parse_receipt_snapshot_limit(file)
}

fn parse_receipt_snapshot_limit(file: std::fs::File) -> Result<u64, DispatchError> {
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            DispatchError::ReceiptPrepare("receipt snapshot configuration is unreadable".into())
        })?;
    if bytes.len() as u64 > MAX_RECEIPT_CONFIG_BYTES {
        return Err(DispatchError::ReceiptPrepare(
            "receipt snapshot configuration is invalid".into(),
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
        DispatchError::ReceiptPrepare("receipt snapshot configuration is invalid".into())
    })?;
    parse_receipt_snapshot_limit_value(&value)
}

fn parse_receipt_snapshot_limit_value(value: &serde_json::Value) -> Result<u64, DispatchError> {
    let Some(limit) = value.get("receiptSnapshotMaxBytes") else {
        return Ok(DEFAULT_RECEIPT_SNAPSHOT_MAX_BYTES);
    };
    let Some(limit) = limit
        .as_u64()
        .filter(|n| *n > 0 && *n <= MAX_RECEIPT_SNAPSHOT_MAX_BYTES)
    else {
        return Err(DispatchError::ReceiptPrepare(
            "receipt snapshot configuration is invalid".into(),
        ));
    };
    Ok(limit)
}

fn reject_oversized_existing_receipt(
    prepared: &PreparedReceipt,
    limit: u64,
) -> Result<(), DispatchError> {
    match std::fs::metadata(&prepared.path) {
        Ok(metadata) if metadata.is_file() && metadata.len() > limit => Err(
            DispatchError::ReceiptPrepare("receipt exceeds configured snapshot limit".into()),
        ),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DispatchError::ReceiptPrepare(
            "receipt cannot be inspected".into(),
        )),
    }
}

fn validated_receipt_snapshot(
    prepared: &PreparedReceipt,
    limit: u64,
) -> Result<Option<ReceiptSnapshot>, DispatchError> {
    reject_link_components_absolute(&prepared.path)?;
    let file = match std::fs::File::open(&prepared.path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(DispatchError::ReceiptPrepare(
                "receipt cannot be read".into(),
            ));
        }
    };
    let metadata = file
        .metadata()
        .map_err(|_| DispatchError::ReceiptPrepare("receipt cannot be inspected".into()))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(DispatchError::ReceiptPrepare(
            "receipt exceeds configured snapshot limit or is empty".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DispatchError::ReceiptPrepare("receipt cannot be read".into()))?;
    let after = std::fs::metadata(&prepared.path)
        .map_err(|_| DispatchError::ReceiptPrepare("receipt cannot be inspected".into()))?;
    if bytes.is_empty() || bytes.len() as u64 > limit || after.len() != metadata.len() {
        return Err(DispatchError::ReceiptPrepare(
            "receipt changed during bounded snapshot".into(),
        ));
    }
    Ok(Some(ReceiptSnapshot {
        path: prepared.path.clone(),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        bytes,
    }))
}

impl Drop for PreparedReceipt {
    fn drop(&mut self) {
        if self.release_on_drop {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

fn retain_receipt_lease(prepared_receipt: &mut Option<PreparedReceipt>) {
    if let Some(prepared) = prepared_receipt.as_mut() {
        prepared.retain_lease();
    }
}

fn release_receipt_into_result(
    prepared_receipt: &mut Option<PreparedReceipt>,
    result: &mut DispatchResult,
) -> Option<String> {
    let error = prepared_receipt
        .as_mut()
        .and_then(|prepared| prepared.release_checked().err())?;
    result.terminal_state = TerminalState::DisconnectedPartial;
    if !result.stderr.is_empty() {
        result.stderr.push('\n');
    }
    let evidence = format!("{RECEIPT_LEASE_CLEANUP_MARKER}: {error}");
    result.stderr.push_str(&evidence);
    Some(evidence)
}

fn write_log_with_cleanup_provenance(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
    cleanup_error: Option<&str>,
) -> Result<(), DispatchError> {
    match write_log_with_attempt(path, cfg, timing, result) {
        Ok(()) => Ok(()),
        Err(log_error) => match cleanup_error {
            Some(cleanup_error) => Err(DispatchError::ReceiptCleanup(format!(
                "{cleanup_error}; terminal log write also failed: {log_error}"
            ))),
            None => Err(log_error),
        },
    }
}

#[derive(Clone, Copy)]
struct LogTiming<'a> {
    start_ts: &'a str,
    end_ts: &'a str,
    duration_ms: u64,
    attempt_token: &'a str,
}

/// Resolve and prepare one receipt path for local execution or remote fetch.
/// The lease is always stored under the managed receipts root, including for an
/// external explicit destination, so preparation never mutates external paths.
pub(crate) fn prepare_receipt_path(
    configured_workdir: &Path,
    configured: &Path,
) -> Result<PreparedReceipt, DispatchError> {
    prepare_receipt_path_with_owner(configured_workdir, configured, "legacy")
}

pub(crate) fn prepare_receipt_path_with_owner(
    configured_workdir: &Path,
    configured: &Path,
    owner_token: &str,
) -> Result<PreparedReceipt, DispatchError> {
    let workdir = absolute_lexical(configured_workdir)?;
    let receipt = if configured.is_absolute() {
        normalize_lexical(configured)
    } else {
        normalize_lexical(&workdir.join(configured))
    };
    let managed_root = normalize_lexical(&workdir.join(PIPELINE_ROOT));
    let lock_root = normalize_lexical(&workdir.join(LEASE_ROOT));

    reject_link_components_absolute(&managed_root)?;
    std::fs::create_dir_all(&lock_root).map_err(|error| {
        DispatchError::ReceiptPrepare(format!(
            "failed to create receipt lease directory '{}': {error}",
            lock_root.display()
        ))
    })?;
    reject_link_components_absolute(&lock_root)?;

    if receipt.starts_with(&lock_root) {
        return Err(DispatchError::ReceiptPrepare(format!(
            "receipt '{}' targets reserved dispatcher lease directory '{}'",
            receipt.display(),
            lock_root.display()
        )));
    }

    let lock_path = lock_root.join(format!("{:016x}.lock", receipt_lock_hash(&receipt)));
    let mut lock_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to acquire receipt lease '{}' for '{}': {error}",
                lock_path.display(),
                receipt.display()
            ))
        })?;
    if let Err(error) = writeln!(
        lock_file,
        "receipt={}\nowner_token={}",
        receipt.display(),
        sanitize_header_value(owner_token)
    ) {
        drop(lock_file);
        let primary_error = DispatchError::ReceiptPrepare(format!(
            "failed to initialize receipt lease '{}': {error}",
            lock_path.display()
        ));
        return match std::fs::remove_file(&lock_path) {
            Ok(()) => Err(primary_error),
            Err(cleanup_error) => Err(DispatchError::ReceiptPrepareCleanup(format!(
                "failed to release partially initialized lease '{}': {cleanup_error}; primary preparation failure: {primary_error}",
                lock_path.display()
            ))),
        };
    }
    drop(lock_file);

    let mut prepared = PreparedReceipt {
        path: receipt.clone(),
        lock_path,
        release_on_drop: true,
    };

    let prepare_result = (|| -> Result<(), DispatchError> {
        let managed_receipt = receipt.starts_with(&managed_root)
            && !receipt.starts_with(&lock_root)
            && receipt
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".receipt.md"));
        if managed_receipt {
            reject_link_components_absolute(&receipt)?;
            match receipt.try_exists() {
                Ok(true) => std::fs::remove_file(&receipt).map_err(|error| {
                    DispatchError::ReceiptPrepare(format!(
                        "failed to invalidate managed receipt '{}': {error}",
                        receipt.display()
                    ))
                })?,
                Ok(false) => {}
                Err(error) => {
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "failed to inspect managed receipt '{}': {error}",
                        receipt.display()
                    )));
                }
            }
        } else {
            reject_link_components_absolute(&receipt)?;
            match receipt.try_exists() {
                Ok(true) => {
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "explicit receipt '{}' already exists outside managed root '{}'; refusing to delete or reuse it",
                        receipt.display(),
                        managed_root.display()
                    )));
                }
                Ok(false) => {}
                Err(error) => {
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "failed to inspect explicit receipt '{}': {error}",
                        receipt.display()
                    )));
                }
            }
        }
        Ok(())
    })();
    if let Err(primary_error) = prepare_result {
        return match prepared.release_checked() {
            Ok(()) => Err(primary_error),
            Err(cleanup_error) => Err(DispatchError::ReceiptPrepareCleanup(format!(
                "{cleanup_error}; primary preparation failure: {primary_error}"
            ))),
        };
    }

    Ok(prepared)
}

fn receipt_lock_hash(path: &Path) -> u64 {
    let rendered = path.to_string_lossy();
    #[cfg(windows)]
    let rendered = rendered.to_ascii_lowercase();
    #[cfg(not(windows))]
    let rendered = rendered.into_owned();

    rendered
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
}

fn absolute_lexical(path: &Path) -> Result<PathBuf, DispatchError> {
    if path.is_absolute() {
        return Ok(normalize_lexical(path));
    }
    std::env::current_dir()
        .map(|cwd| normalize_lexical(&cwd.join(path)))
        .map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to resolve workdir '{}': {error}",
                path.display()
            ))
        })
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir | Component::Normal(_) => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn reject_link_components_absolute(path: &Path) -> Result<(), DispatchError> {
    let mut ancestors: Vec<_> = path.ancestors().collect();
    ancestors.reverse();
    for cursor in ancestors {
        match std::fs::symlink_metadata(cursor) {
            Ok(metadata) if metadata_is_link_like(&metadata) => {
                return Err(DispatchError::ReceiptPrepare(format!(
                    "receipt path contains a symlink or reparse point '{}'; refusing freshness mutation",
                    cursor.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(DispatchError::ReceiptPrepare(format!(
                    "failed to inspect receipt component '{}': {error}",
                    cursor.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn metadata_is_link_like(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn metadata_is_link_like(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// Check if an executable is findable in PATH.
pub fn is_available(name: &str) -> bool {
    resolve_executor_availability(name).permits_attempt()
}

fn resolve_executor_availability(name: &str) -> crate::availability::Availability {
    let path = std::env::var("PATH").ok();
    #[cfg(windows)]
    let path_ext = std::env::var("PATHEXT").ok();
    #[cfg(not(windows))]
    let path_ext: Option<String> = None;
    let explicit = if Path::new(name).components().count() > 1 {
        vec![PathBuf::from(name)]
    } else {
        Vec::new()
    };
    let spec = crate::availability::SearchSpec {
        operation: "resolve executor launch path",
        name,
        explicit_paths: &explicit,
        path: path.as_deref(),
        path_ext: path_ext.as_deref(),
        windows: cfg_windows(),
    };
    crate::availability::resolve(&spec)
}

fn availability_summary(availability: &crate::availability::Availability) -> &'static str {
    match availability {
        crate::availability::Availability::Available { .. } => "launch path resolved",
        crate::availability::Availability::Denied { .. } => "launch path access was denied",
        crate::availability::Availability::Unknown { .. } => "launch path could not be resolved",
        crate::availability::Availability::Missing { .. } => "launch path was not found",
    }
}

#[cfg(windows)]
fn cfg_windows() -> bool {
    true
}
#[cfg(not(windows))]
fn cfg_windows() -> bool {
    false
}

pub fn executor_readiness(executor: &str) -> Readiness {
    let known = matches!(
        executor.to_ascii_lowercase().as_str(),
        "copilot" | "claude" | "codex" | "agy" | "opencode"
    );
    if known && !resolve_executor_availability(executor).permits_attempt() {
        return Readiness::Unknown {
            message: "executor launch path is denied, missing, or could not be resolved"
                .to_string(),
        };
    }
    match executor.to_ascii_lowercase().as_str() {
        "copilot" => {
            let has_token = COPILOT_TOKEN_VARS.iter().any(|name| env_var_present(name));
            let has_local_state = copilot_local_state_exists();
            copilot_readiness_from(has_token, has_local_state)
        }
        "claude" => probe_readiness(
            "claude",
            CLAUDE_TOKEN_VARS,
            ".claude",
            "run `claude` then `/login`, or set ANTHROPIC_API_KEY for headless use",
        ),
        "codex" => {
            // Nested Codex needs more than `where codex` success: when `codex exec`
            // cannot clean up its arg0 temp shim or resolve a PATH alias it emits an
            // access-denied warning and the nested run fails, even though the CLI is
            // on PATH. Probe `codex exec --help` and classify that output.
            let has_token = CODEX_TOKEN_VARS.iter().any(|name| env_var_present(name));
            let has_local_state = home_subdir_exists(".codex");
            codex_readiness_from(has_token, has_local_state, &codex_probe_output())
        }
        "agy" => {
            let has_token = AGY_TOKEN_VARS.iter().any(|name| env_var_present(name));
            let has_agy_dir = home_subdir_exists(".agy");
            let has_gemini_antigravity_dir = home_subdir_exists(".gemini/antigravity-cli");
            agy_readiness_from(has_token, has_agy_dir, has_gemini_antigravity_dir)
        }
        "opencode" => probe_readiness(
            "opencode",
            OPENCODE_TOKEN_VARS,
            ".opencode",
            "run `opencode auth login`, or set OPENCODE_API_KEY for headless use",
        ),
        _ => Readiness::Unknown {
            message: format!(
                "executor '{executor}' has no dedicated readiness probe yet; allowing dispatch"
            ),
        },
    }
}

fn env_var_present(name: &str) -> bool {
    std::env::var(name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

fn copilot_local_state_exists() -> bool {
    home_subdir_exists(".copilot")
}

fn home_subdir_exists(name: &str) -> bool {
    dirs::home_dir()
        .map(|home| home.join(name).exists())
        .unwrap_or(false)
}

/// Generic per-executor readiness probe (mirrors [`copilot_readiness_from`]):
/// a present auth token env var → `Ready`; a local state dir present but
/// headless auth unconfirmable without a dedicated status command → `Unknown`
/// (allow dispatch); neither → `Unauthenticated` with a fix hint. This gives
/// each executor a distinct fail-fast `Unauthenticated` signal before spawn
/// instead of discovering the failure as a timeout.
fn probe_readiness(executor: &str, token_vars: &[&str], state_dir: &str, hint: &str) -> Readiness {
    if token_vars.iter().any(|name| env_var_present(name)) {
        return Readiness::Ready;
    }
    if home_subdir_exists(state_dir) {
        return Readiness::Unknown {
            message: format!(
                "{executor} has local state under ~/{state_dir} but headless authentication \
                 could not be confirmed without a dedicated status command; allowing dispatch"
            ),
        };
    }
    Readiness::Unauthenticated {
        hint: hint.to_string(),
    }
}

/// `true` when a `codex exec` probe output carries an access-denied signal —
/// an arg0 temp-shim cleanup failure or a PATH-alias resolution denial. These
/// mean the nested executor will fail to launch even though `codex` is on PATH.
fn codex_probe_shows_access_denied(probe_output: &str) -> bool {
    let lower = probe_output.to_ascii_lowercase();
    const DENIAL_MARKERS: &[&str] = &[
        "access is denied",
        "permission denied",
        "operation not permitted",
        "os error 5",
    ];
    DENIAL_MARKERS.iter().any(|m| lower.contains(m))
}

/// Codex-specific readiness classifier (pure): an access-denied probe warning
/// (arg0 cleanup / PATH alias) yields a degraded readiness even when a token or
/// local state is present, because the nested executor will fail to launch.
/// Otherwise it falls back to the standard token → `Ready`, local-state →
/// `Unknown` (allow), neither → `Unauthenticated` ladder.
fn codex_readiness_from(has_token: bool, has_local_state: bool, probe_output: &str) -> Readiness {
    if probe_output.starts_with("probe failed:") {
        return Readiness::Unknown {
            message: "codex readiness probe could not be completed; allowing dispatch".to_string(),
        };
    }
    if codex_probe_shows_access_denied(probe_output) {
        return Readiness::Unknown {
            message: "codex nested-executor readiness DEGRADED: the `codex exec` probe reported an \
                      access-denied warning (arg0 temp-shim cleanup or PATH-alias resolution). The \
                      nested executor may fail to launch even though `codex` is on PATH. Remediation: \
                      ensure the temp directory is writable and PATH resolves the real `codex` binary \
                      (not a restricted alias), or run codex with write approval outside the sandbox"
                .to_string(),
        };
    }
    if has_token {
        return Readiness::Ready;
    }
    if has_local_state {
        return Readiness::Unknown {
            message:
                "codex has local state under ~/.codex but headless authentication could not be \
                      confirmed without a dedicated status command; allowing dispatch"
                    .to_string(),
        };
    }
    Readiness::Unauthenticated {
        hint: "run `codex login`, or set OPENAI_API_KEY for headless use".to_string(),
    }
}

/// Run `codex exec --help` and return the combined stdout+stderr or a failure
/// marker. A failed probe must not be treated as authentication evidence.
fn codex_probe_output() -> String {
    bounded_probe("codex", &["exec", "--help"])
        .unwrap_or_else(|error| format!("probe failed: {error}"))
}

fn bounded_probe(executable: &str, args: &[&str]) -> Result<String, String> {
    let path = match resolve_executor_availability(executable) {
        crate::availability::Availability::Available { path, .. } => path,
        _ => return Err("executable is not resolvable".into()),
    };
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    bounded_probe_command(build_command(&path, &args), READINESS_PROBE_TIMEOUT)
}

fn bounded_probe_command(mut command: Command, timeout: Duration) -> Result<String, String> {
    use std::io::Read;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, termination) =
        spawn_contained(&mut command).map_err(|e| format!("probe launch failed: {e}"))?;
    let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        pipes.push(Box::new(pipe));
    }
    if let Some(pipe) = child.stderr.take() {
        pipes.push(Box::new(pipe));
    }
    let pipe_count = pipes.len();
    let (tx, rx) = mpsc::channel();
    for pipe in pipes {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut pipe = pipe;
            let result = pipe.read_to_end(&mut bytes);
            let _ = tx.send((bytes, result));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| {
            let _ = child.kill();
            format!("probe wait failed: {e}")
        })? {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            None => {
                termination.terminate(child.id());
                let _ = child.kill();
                let _ = child.try_wait();
                return Err("probe timed out".into());
            }
        }
    };
    let mut output = Vec::new();
    let mut drained = 0;
    while drained < pipe_count {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            termination.terminate(child.id());
            return Err("probe pipe drain timed out".into());
        };
        match rx.recv_timeout(remaining) {
            Ok((bytes, Ok(_))) => {
                output.extend(bytes);
                drained += 1;
            }
            Ok((_, Err(e))) => return Err(format!("probe pipe read failed: {e}")),
            Err(_) => {
                termination.terminate(child.id());
                return Err("probe pipe drain timed out".into());
            }
        }
    }
    if !status.success() {
        return Err(format!(
            "probe exited with status {}",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// agy-specific readiness: recognises both `~/.agy/` (Linux/macOS) and
/// `~/.gemini/antigravity-cli/` (Windows OAuth state) as valid local auth.
/// Mirrors `copilot_readiness_from` — pure fn, injected booleans, no real fs.
fn agy_readiness_from(
    has_token: bool,
    has_agy_dir: bool,
    has_gemini_antigravity_dir: bool,
) -> Readiness {
    if has_token {
        return Readiness::Ready;
    }
    if has_agy_dir || has_gemini_antigravity_dir {
        return Readiness::Unknown {
            message: "agy has local auth state but headless authentication could not be confirmed \
                      without a dedicated status command; allowing dispatch"
                .to_string(),
        };
    }
    Readiness::Unauthenticated {
        hint: "authenticate the Antigravity/Gemini CLI (`agy auth login`), or set \
               GEMINI_API_KEY for headless use"
            .to_string(),
    }
}

fn copilot_readiness_from(has_token: bool, has_local_state: bool) -> Readiness {
    if has_token {
        return Readiness::Ready;
    }

    if has_local_state {
        return Readiness::Unknown {
            message: "copilot has local state under ~/.copilot but headless authentication could not be confirmed without a dedicated status command; allowing dispatch".to_string(),
        };
    }

    Readiness::Unauthenticated {
        hint: "run `copilot login` or set `COPILOT_GITHUB_TOKEN` / `GH_TOKEN` for headless use"
            .to_string(),
    }
}

/// Build a [`Command`] for `executor`, resolving Windows script shims that
/// `CreateProcess` cannot launch directly.
///
/// On Windows, an executor installed as a `.cmd`/`.bat`/`.ps1` shim (e.g.
/// npm's `codex.cmd`) cannot be spawned by `Command::new("codex")`, because
/// `CreateProcess` only appends `.exe` when no extension is given. This caused
/// `spawn failed: program not found` even though `where codex` succeeded.
///
/// This helper resolves the full path (preferring `.exe`, then `.cmd`/`.bat`,
/// then `.ps1`) and wraps shim scripts through their interpreter so stdin is
/// still piped through to the underlying tool. On non-Windows it is a direct
/// `Command::new(executor)`.
/// Converts a Windows verbatim path text to its plain absolute form.
/// `\\?\C:\x` becomes `C:\x`, `\\?\UNC\srv\share` becomes `\\srv\share`, other text is unchanged.
#[cfg_attr(not(windows), allow(dead_code))]
fn plain_windows_path_text(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    text.to_string()
}

/// Sanitizes a plan slug into a filesystem-safe directory component. Letters, digits, `.`, `_`
/// and `-` pass through, everything else becomes `-`, and an empty or all-dot result becomes
/// `unknown-plan`.
pub fn sanitize_scope_component(slug: &str) -> String {
    let sanitized: String = slug
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '-',
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "unknown-plan".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Plan scope of a prompt or source plan path: the file name without its `.prompt.md` or `.md`
/// suffix, sanitized. A scope that starts with `.` or is exactly eight digits is refused.
pub fn plan_scope_from_prompt(path: &Path) -> Result<String, String> {
    let slug = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| {
            name.strip_suffix(".prompt.md")
                .or_else(|| name.strip_suffix(".md"))
        })
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| format!("cannot derive a plan scope from '{}'", path.display()))?;
    let scope = sanitize_scope_component(slug);
    if scope.starts_with('.') || (scope.len() == 8 && scope.chars().all(|c| c.is_ascii_digit())) {
        return Err(format!("refused plan scope '{scope}'"));
    }
    Ok(scope)
}

const SLOT_TARGET_PATH_LIMIT: usize = 100;
const SLOT_POINTER_FILE: &str = "test-slot.current.json";

fn slot_directory_name(slot: usize) -> &'static str {
    if slot == 0 {
        "base"
    } else {
        "head"
    }
}

pub(crate) fn plan_slot_relative_dir(scope: &str, slot: usize) -> String {
    format!(
        "{PIPELINE_ROOT}/{scope}/cargo-target-{}",
        slot_directory_name(slot)
    )
}

/// Cargo target directory of one build slot of a plan. Slot 0 is the base build and slot 1 is
/// the head build. The directory lives under the plan pipeline directory while its absolute
/// path stays within the MSVC linker limit. A longer path moves under `temp_root` at a name
/// derived from the normalized workdir and the slot. The workdir is canonicalized and, on
/// Windows, kept in its plain form.
pub fn plan_slot_cargo_target_dir(
    workdir: &Path,
    scope: &str,
    slot: usize,
    temp_root: &Path,
) -> PathBuf {
    use sha2::Digest;
    let root = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    #[cfg(windows)]
    let root = PathBuf::from(plain_windows_path_text(&root.to_string_lossy()));
    let preferred = root.join(plan_slot_relative_dir(scope, slot));
    if preferred.as_os_str().to_string_lossy().chars().count() <= SLOT_TARGET_PATH_LIMIT {
        return preferred;
    }
    let digest = format!(
        "{:x}",
        sha2::Sha256::digest(
            format!("{}|{}", root.display(), slot_directory_name(slot)).as_bytes()
        )
    );
    temp_root.join("gal-t").join(&digest[..16])
}

fn head_slot_number_from_pointer(workdir: &Path, scope: &str) -> usize {
    std::fs::read(
        workdir
            .join(PIPELINE_ROOT)
            .join(scope)
            .join(SLOT_POINTER_FILE),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    .and_then(|record| record["slot"].as_u64())
    .filter(|slot| *slot <= 1)
    .map_or(0, |slot| slot as usize)
}

fn apply_routed_cargo_target_dir(command: &mut Command, workdir: &Path, prompt: &Path) {
    let Ok(scope) = plan_scope_from_prompt(prompt) else {
        return;
    };
    let slot = head_slot_number_from_pointer(workdir, &scope);
    command.env(
        "CARGO_TARGET_DIR",
        plan_slot_cargo_target_dir(workdir, &scope, slot, &std::env::temp_dir()),
    );
}

fn build_command(resolved: &Path, args: &[String]) -> Command {
    #[cfg(target_os = "windows")]
    {
        let resolved = resolved.to_string_lossy().into_owned();
        let lower = resolved.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").arg(&resolved).args(args);
            return cmd;
        }
        if lower.ends_with(".ps1") {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&resolved)
                .args(args);
            return cmd;
        }
        let mut cmd = Command::new(&resolved);
        cmd.args(args);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new(resolved);
        cmd.args(args);
        cmd
    }
}

/// Resolve `name` to a launchable full path on Windows via `where`, preferring
/// directly-runnable images over shell-script shims.
///
/// `where codex` may return several lines — the extensionless Bash shim, plus
/// `codex.cmd` and `codex.ps1`. We must skip the extensionless shim (Rust
/// cannot exec it) and prefer, in order: `.exe`, `.com`, `.cmd`, `.bat`, `.ps1`.
/// The strongest containment-based kill available for timeout cleanup, ahead
/// of [`kill_process_tree`]'s own kill (which becomes the Windows-only
/// fallback — see `spawn_executor`'s timeout branch).
pub(crate) enum PrimaryTermination {
    #[cfg(target_os = "windows")]
    WindowsJob(windows_containment::JobHandle),
    /// Unix (and any other target): the process-group `kill_process_tree`
    /// already targets via negative PGID is itself the primary termination —
    /// no separate handle is needed.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    ProcessTree,
}

impl PrimaryTermination {
    /// Fire primary termination. Best-effort; the caller confirms exit via
    /// the child's own wait channel, not this call's return value.
    pub(crate) fn terminate(&self, pid: u32) {
        match self {
            #[cfg(target_os = "windows")]
            PrimaryTermination::WindowsJob(job) => windows_containment::terminate_job(*job),
            PrimaryTermination::ProcessTree => kill_process_tree(pid),
        }
    }
}

/// Closes the Windows Job handle exactly once, on every code path that drops
/// `PrimaryTermination` — the normal-completion path just as much as the
/// timeout-cleanup path. A manual `close()` call would be easy to forget on
/// one of `spawn_executor`'s several match arms and silently leak the handle
/// again (the exact leak this bounded-cleanup rework exists to fix); `Drop`
/// cannot be skipped.
impl Drop for PrimaryTermination {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if let PrimaryTermination::WindowsJob(job) = self {
            windows_containment::close_job(*job);
        }
    }
}

/// Spawn `command`, contained before it ever executes: on Windows, suspended
/// and assigned to a kill-on-close Job Object, resumed only after assignment
/// succeeds; on Unix, placed in its own process group. Any containment
/// failure terminates and reaps the child before returning the error.
pub(crate) fn spawn_contained(
    command: &mut Command,
) -> std::io::Result<(std::process::Child, PrimaryTermination)> {
    #[cfg(target_os = "windows")]
    {
        let (child, job) = windows_containment::spawn_contained(command)?;
        Ok((child, PrimaryTermination::WindowsJob(job)))
    }
    #[cfg(unix)]
    {
        let child = unix_containment::spawn_contained(command)?;
        Ok((child, PrimaryTermination::ProcessTree))
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        Ok((command.spawn()?, PrimaryTermination::ProcessTree))
    }
}

/// A contained invocation. Callers authorize executable provenance and argv before construction.
/// Bounded invocations provide a complete environment and immutable executable digest.
pub struct RegressionProcessRequest<'a> {
    program: Option<(&'a Path, &'a str)>,
    environment: Option<&'a [(std::ffi::OsString, std::ffi::OsString)]>,
    deadlines: Option<(Instant, Instant, Instant)>,
    cancellation: Option<&'a std::sync::atomic::AtomicBool>,
    workdir: &'a Path,
    argv: &'a [String],
    stdout: &'a std::fs::File,
    stderr: &'a std::fs::File,
}

impl<'a> RegressionProcessRequest<'a> {
    pub fn new(
        workdir: &'a Path,
        argv: &'a [String],
        stdout: &'a std::fs::File,
        stderr: &'a std::fs::File,
    ) -> Self {
        Self {
            program: None,
            environment: None,
            deadlines: None,
            cancellation: None,
            workdir,
            argv,
            stdout,
            stderr,
        }
    }

    /// Use only a selected Cargo artifact or an executable authorized by trusted configuration.
    /// The digest is checked again before launch. Shell interpretation is never added.
    pub fn with_program(mut self, path: &'a Path, sha256: &'a str) -> Self {
        self.program = Some((path, sha256));
        self
    }

    pub fn with_environment(
        mut self,
        environment: &'a [(std::ffi::OsString, std::ffi::OsString)],
    ) -> Self {
        self.environment = Some(environment);
        self
    }

    /// All setup, execution and cleanup share this monotonic budget, at most 300 seconds.
    pub fn with_deadlines(
        mut self,
        started: Instant,
        stop_at: Instant,
        cleanup_at: Instant,
    ) -> Self {
        self.deadlines = Some((started, stop_at, cleanup_at));
        self
    }

    pub fn with_cancellation(mut self, cancellation: &'a std::sync::atomic::AtomicBool) -> Self {
        self.cancellation = Some(cancellation);
        self
    }
}

#[derive(Debug)]
pub struct RegressionProcessIdentity {
    pid: u32,
    process_birth: Option<String>,
}
impl RegressionProcessIdentity {
    pub fn pid(&self) -> u32 {
        self.pid
    }
    pub fn process_birth(&self) -> Option<&str> {
        self.process_birth.as_deref()
    }
}

#[derive(Debug)]
pub struct RegressionProcessResult {
    process: Option<RegressionProcessIdentity>,
    outcome: RegressionProcessOutcome,
    duration_ms: u64,
}
impl RegressionProcessResult {
    pub fn process(&self) -> Option<&RegressionProcessIdentity> {
        self.process.as_ref()
    }
    pub fn outcome(&self) -> &RegressionProcessOutcome {
        &self.outcome
    }
    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegressionTerminationReason {
    StartEvidenceRejected,
    Deadline,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegressionFailureStage {
    Spawn,
    StartEvidence,
    Wait,
    Cleanup,
}
#[derive(Debug)]
pub enum RegressionProcessOutcome {
    NotStarted {
        error: String,
    },
    Exited {
        code: Option<i32>,
    },
    Terminated {
        reason: RegressionTerminationReason,
    },
    Unconfirmed {
        stage: RegressionFailureStage,
        error: String,
    },
}
impl RegressionProcessOutcome {
    pub fn is_not_started(&self) -> bool {
        matches!(self, Self::NotStarted { .. })
    }
    pub fn exit_code(&self) -> Option<Option<i32>> {
        if let Self::Exited { code } = self {
            Some(*code)
        } else {
            None
        }
    }
    pub fn termination_reason(&self) -> Option<RegressionTerminationReason> {
        if let Self::Terminated { reason } = self {
            Some(*reason)
        } else {
            None
        }
    }
    pub fn failure_stage(&self) -> Option<RegressionFailureStage> {
        if let Self::Unconfirmed { stage, .. } = self {
            Some(*stage)
        } else {
            None
        }
    }
}

fn regression_identity(pid: u32) -> RegressionProcessIdentity {
    RegressionProcessIdentity {
        pid,
        process_birth: process_birth_identity(pid),
    }
}

#[cfg(test)]
mod regression_process_tests {
    use super::*;

    fn run(fault: u8, reject: bool) -> RegressionProcessResult {
        REGRESSION_FAULT.with(|value| value.set(fault));
        REGRESSION_REACHED.with(|value| value.set(0));
        let dir = tempfile::tempdir().unwrap();
        let stdout = std::fs::File::create(dir.path().join("out")).unwrap();
        let stderr = std::fs::File::create(dir.path().join("err")).unwrap();
        let args = vec!["test".to_owned(), "--help".to_owned()];
        let request = RegressionProcessRequest::new(dir.path(), &args, &stdout, &stderr);
        let result = run_contained_regression(&request, &mut |_| {
            if reject {
                Err(std::io::Error::other("rejected"))
            } else {
                Ok(())
            }
        });
        assert_eq!(REGRESSION_REACHED.with(|value| value.get()) & fault, fault);
        if fault == 16 {
            assert!(std::fs::read(dir.path().join("out")).unwrap().is_empty());
        }
        REGRESSION_FAULT.with(|value| value.set(0));
        result
    }

    #[test]
    fn wait_failure_retains_identity() {
        let result = run(4, false);
        assert!(result.process().is_some());
        assert_eq!(
            result.outcome().failure_stage(),
            Some(RegressionFailureStage::Wait)
        );
    }

    #[test]
    fn cleanup_uncertainty_retains_identity() {
        let result = run(8, true);
        assert!(result.process().is_some());
        assert_eq!(
            result.outcome().failure_stage(),
            Some(RegressionFailureStage::Cleanup)
        );
    }

    #[test]
    fn wait_and_cleanup_uncertainty_retains_identity() {
        let result = run(4 | 8, false);
        assert!(result.process().is_some());
        assert_eq!(
            result.outcome().failure_stage(),
            Some(RegressionFailureStage::Cleanup)
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_time_unix_custody_failure_retains_identity() {
        let dir = tempfile::tempdir().unwrap();
        let stdout = std::fs::File::create(dir.path().join("out")).unwrap();
        let stderr = std::fs::File::create(dir.path().join("err")).unwrap();
        let executable = std::env::current_exe().unwrap();
        let digest = format!("{:x}", Sha256::digest(std::fs::read(&executable).unwrap()));
        let args = vec!["--help".to_owned()];
        let environment: Vec<_> = std::env::vars_os().collect();
        let start = Instant::now();
        let request = RegressionProcessRequest::new(dir.path(), &args, &stdout, &stderr)
            .with_program(&executable, &digest)
            .with_environment(&environment)
            .with_deadlines(
                start,
                start + Duration::from_secs(2),
                start + Duration::from_secs(4),
            );
        for (fault, stage) in [
            (32, RegressionFailureStage::Cleanup),
            (4, RegressionFailureStage::Wait),
            (8, RegressionFailureStage::Cleanup),
        ] {
            REGRESSION_FAULT.with(|value| value.set(fault));
            let result = run_contained_regression(&request, &mut |_| Ok(()));
            REGRESSION_FAULT.with(|value| value.set(0));
            assert!(result.process().is_some());
            assert_eq!(result.outcome().failure_stage(), Some(stage));
            assert!(result.outcome().exit_code().is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn pre_resume_cancellation_retains_identity_without_running() {
        let result = run(16, false);
        assert!(result.process().is_some());
        assert_eq!(
            result.outcome().termination_reason(),
            Some(RegressionTerminationReason::Cancelled)
        );
    }

    #[cfg(windows)]
    #[test]
    fn suspended_child_failures_retain_identity() {
        for stage in [1, 2] {
            let result = run(stage, false);
            assert!(result.process().is_some());
            assert!(result.outcome().is_not_started());
        }
    }
}

#[cfg(test)]
thread_local! {
    static REGRESSION_FAULT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static REGRESSION_REACHED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn regression_fault(stage: u8) -> bool {
    REGRESSION_REACHED.with(|reached| reached.set(reached.get() | stage));
    REGRESSION_FAULT.with(|fault| fault.get() & stage != 0)
}

fn regression_cleanup(
    child: &mut std::process::Child,
    termination: &PrimaryTermination,
    deadline: Instant,
) -> std::io::Result<()> {
    let pid = child.id();
    termination.terminate(pid);
    #[cfg(test)]
    if regression_fault(8) {
        return Err(std::io::Error::other("injected cleanup uncertainty"));
    }
    let mut reaped = false;
    loop {
        if !reaped {
            reaped = child.try_wait()?.is_some();
        }
        if reaped && regression_containment_empty(termination, pid)? && Instant::now() <= deadline {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "containment cleanup was not confirmed",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn regression_containment_empty(
    termination: &PrimaryTermination,
    pid: u32,
) -> std::io::Result<bool> {
    match termination {
        #[cfg(target_os = "windows")]
        PrimaryTermination::WindowsJob(job) => windows_containment::job_empty(*job),
        #[cfg(unix)]
        PrimaryTermination::ProcessTree => {
            let result = unsafe { libc::kill(-(pid as libc::pid_t), 0) };
            if result == 0 {
                Ok(false)
            } else {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) {
                    Ok(true)
                } else {
                    Err(error)
                }
            }
        }
        #[cfg(not(unix))]
        PrimaryTermination::ProcessTree => {
            let _ = pid;
            Err(std::io::Error::other("containment cannot be confirmed"))
        }
    }
}

fn regression_observe_exit(
    child: &mut std::process::Child,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // Keep the group leader unreaped until cleanup has signalled its group.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        let status = unsafe { info.si_status() };
        let raw = if info.si_code == libc::CLD_EXITED {
            status << 8
        } else {
            status
        };
        Ok(Some(std::process::ExitStatus::from_raw(raw)))
    }
    #[cfg(not(unix))]
    {
        child.try_wait()
    }
}

#[cfg(unix)]
fn regression_group_custody(pid: u32, birth: Option<&str>) -> std::io::Result<()> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let waited = unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if waited != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
    if pgid != pid as libc::pid_t {
        #[cfg(target_os = "macos")]
        let exited_leader = pgid == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            && unsafe { info.si_pid() } == pid as libc::pid_t;
        #[cfg(not(target_os = "macos"))]
        let exited_leader = false;
        if !exited_leader {
            return Err(std::io::Error::other("owned process group not retained"));
        }
    }
    #[cfg(target_os = "linux")]
    if birth.is_none() || process_birth_identity(pid).as_deref() != birth {
        return Err(std::io::Error::other("leader birth identity not retained"));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = birth;
    Ok(())
}

pub fn run_contained_regression(
    request: &RegressionProcessRequest<'_>,
    on_started: &mut dyn FnMut(&RegressionProcessIdentity) -> std::io::Result<()>,
) -> RegressionProcessResult {
    let started = request.deadlines.map_or_else(Instant::now, |d| d.0);
    let cleanup_deadline = || {
        request
            .deadlines
            .map_or_else(|| Instant::now() + CLEANUP_GRACE_PERIOD, |d| d.2)
    };
    let stop_reason = || {
        if request
            .cancellation
            .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            Some(RegressionTerminationReason::Cancelled)
        } else if request.deadlines.is_some_and(|d| Instant::now() >= d.1) {
            Some(RegressionTerminationReason::Deadline)
        } else {
            None
        }
    };
    let mut process = None;
    let outcome = (|| {
        #[cfg(not(any(windows, unix)))]
        if request.deadlines.is_some() || request.program.is_some() {
            return RegressionProcessOutcome::NotStarted {
                error: "scope-gap: bounded containment is unavailable".into(),
            };
        }
        if let Some(reason) = stop_reason() {
            return RegressionProcessOutcome::Terminated { reason };
        }
        if let Some((begin, stop, cleanup)) = request.deadlines {
            if begin > Instant::now()
                || stop < begin
                || cleanup < stop
                || cleanup.duration_since(begin) > Duration::from_secs(300)
            {
                return RegressionProcessOutcome::NotStarted {
                    error: "invalid monotonic regression budget".into(),
                };
            }
        }
        if request.deadlines.is_some()
            && (request.program.is_none() || request.environment.is_none())
        {
            return RegressionProcessOutcome::NotStarted {
                error:
                    "bounded regressions require an authorized executable and complete environment"
                        .into(),
            };
        }
        let prepared = (|| -> std::io::Result<Command> {
            let mut command = if let Some((path, expected)) = request.program {
                if request.deadlines.is_none() || request.environment.is_none() {
                    return Err(std::io::Error::other(
                        "explicit programs require deadlines and a complete environment",
                    ));
                }
                if !path.is_absolute() || !path.is_file() || expected.len() != 64 {
                    return Err(std::io::Error::other(
                        "invalid authorized executable identity",
                    ));
                }
                let canonical = std::fs::canonicalize(path)?;
                let path = canonical.as_path();
                let name = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "zsh"
                ) || path
                    .extension()
                    .is_some_and(|v| matches!(v.to_str(), Some("cmd" | "bat" | "ps1")))
                {
                    return Err(std::io::Error::other(
                        "shell programs are not regression entry points",
                    ));
                }
                #[cfg(windows)]
                {
                    if !path
                        .extension()
                        .is_some_and(|v| v.to_string_lossy().eq_ignore_ascii_case("exe"))
                    {
                        return Err(std::io::Error::other(
                            "bounded programs require a native executable",
                        ));
                    }
                }
                let actual = format!("{:x}", Sha256::digest(std::fs::read(path)?));
                if actual != expected {
                    return Err(std::io::Error::other(
                        "authorized executable digest changed",
                    ));
                }
                Command::new(path)
            } else {
                if request.argv.first().map(String::as_str) != Some("test") {
                    return Err(std::io::Error::other(
                        "Cargo arguments must begin with test",
                    ));
                }
                Command::new("cargo")
            };
            if let Some(environment) = request.environment {
                command
                    .env_clear()
                    .envs(environment.iter().map(|(key, value)| (key, value)));
            }
            command
                .args(request.argv)
                .current_dir(request.workdir)
                .stdin(Stdio::null())
                .stdout(Stdio::from(request.stdout.try_clone()?))
                .stderr(Stdio::from(request.stderr.try_clone()?));
            Ok(command)
        })();
        let mut command = match prepared {
            Ok(command) => command,
            Err(error) => {
                return RegressionProcessOutcome::NotStarted {
                    error: error.to_string(),
                }
            }
        };
        if let Some(reason) = stop_reason() {
            return RegressionProcessOutcome::Terminated { reason };
        }
        #[cfg(target_os = "windows")]
        let spawned = windows_containment::spawn_regression(
            &mut command,
            request.deadlines.map(|d| d.1),
            request.deadlines.map(|d| d.2),
            request.cancellation,
        );
        #[cfg(not(target_os = "windows"))]
        let spawned = spawn_contained(&mut command).map_err(|e| {
            (
                None,
                RegressionProcessOutcome::NotStarted {
                    error: e.to_string(),
                },
            )
        });
        let (mut child, termination) = match spawned {
            Ok(pair) => pair,
            Err((identity, outcome)) => {
                process = identity;
                return outcome;
            }
        };
        let identity = regression_identity(child.id());
        process = Some(identity);
        #[cfg(unix)]
        if request.deadlines.is_some() {
            #[cfg(test)]
            let custody_failed = regression_fault(32);
            #[cfg(not(test))]
            let custody_failed = false;
            let custody = regression_group_custody(
                child.id(),
                process.as_ref().and_then(|p| p.process_birth()),
            );
            if custody_failed || custody.is_err() {
                let cleanup = if custody.is_ok() {
                    regression_cleanup(&mut child, &termination, cleanup_deadline())
                } else {
                    Err(std::io::Error::other("group custody unavailable"))
                };
                return RegressionProcessOutcome::Unconfirmed {
                    stage: RegressionFailureStage::Cleanup,
                    error: format!("owned process group not confirmed; cleanup: {cleanup:?}"),
                };
            }
        }
        let finished = std::sync::atomic::AtomicBool::new(false);
        #[cfg(unix)]
        let birth = process
            .as_ref()
            .and_then(|p| p.process_birth())
            .map(str::to_owned);
        #[cfg(unix)]
        let custody_lost = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            // The watchdog uses the same containment handle while startup evidence is written.
            // It is joined before reaping or dropping that handle, so it cannot target a reused PID.
            #[cfg(windows)]
            let job = match &termination {
                PrimaryTermination::WindowsJob(job) => *job as usize,
                PrimaryTermination::ProcessTree => 0,
            };
            #[cfg(unix)]
            let pgid = child.id();
            let mut watchdog = if request.deadlines.is_some() {
                let spawned = std::thread::Builder::new()
                    .name("regression-cutoff".into())
                    .spawn_scoped(scope, {
                        let finished = &finished;
                        let stop_reason = &stop_reason;
                        #[cfg(unix)]
                        let birth = &birth;
                        #[cfg(unix)]
                        let custody_lost = &custody_lost;
                        move || {
                            while !finished.load(Ordering::Acquire) {
                                if stop_reason().is_some() {
                                    #[cfg(windows)]
                                    if job != 0 {
                                        windows_containment::terminate_job(
                                            job as windows_containment::JobHandle,
                                        );
                                    }
                                    #[cfg(unix)]
                                    if regression_group_custody(pgid, birth.as_deref()).is_ok() {
                                        kill_process_tree(pgid);
                                    } else {
                                        custody_lost.store(true, Ordering::Release);
                                    }
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(5));
                            }
                        }
                    });
                match spawned {
                    Ok(handle) => Some(handle),
                    Err(error) => {
                        return match regression_cleanup(
                            &mut child,
                            &termination,
                            cleanup_deadline(),
                        ) {
                            Ok(()) => RegressionProcessOutcome::Unconfirmed {
                                stage: RegressionFailureStage::Spawn,
                                error: format!("cutoff monitor could not start: {error}"),
                            },
                            Err(cleanup) => RegressionProcessOutcome::Unconfirmed {
                                stage: RegressionFailureStage::Cleanup,
                                error: format!("cutoff monitor: {error}; cleanup: {cleanup}"),
                            },
                        };
                    }
                }
            } else {
                None
            };
            let evidence = match process.as_ref() {
                Some(identity) if request.deadlines.is_some() => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_started(identity)))
                        .unwrap_or_else(|_| {
                            Err(std::io::Error::other("start evidence callback panicked"))
                        })
                }
                Some(identity) => on_started(identity),
                None => Err(std::io::Error::other("missing spawned identity")),
            };
            let mut finish = |child: &mut std::process::Child, outcome| {
                finished.store(true, Ordering::Release);
                if watchdog.take().is_some_and(|handle| handle.join().is_err()) {
                    return RegressionProcessOutcome::Unconfirmed {
                        stage: RegressionFailureStage::Cleanup,
                        error: "containment watchdog failed".into(),
                    };
                }
                #[cfg(unix)]
                if request.deadlines.is_some()
                    && (custody_lost.load(Ordering::Acquire)
                        || regression_group_custody(child.id(), birth.as_deref()).is_err())
                {
                    return RegressionProcessOutcome::Unconfirmed {
                        stage: RegressionFailureStage::Cleanup,
                        error: "owned process group custody lost".into(),
                    };
                }
                match regression_cleanup(child, &termination, cleanup_deadline()) {
                    Ok(()) => outcome,
                    Err(error) => RegressionProcessOutcome::Unconfirmed {
                        stage: RegressionFailureStage::Cleanup,
                        error: error.to_string(),
                    },
                }
            };
            if evidence.is_err() {
                return finish(
                    &mut child,
                    RegressionProcessOutcome::Terminated {
                        reason: RegressionTerminationReason::StartEvidenceRejected,
                    },
                );
            }
            loop {
                if let Some(reason) = stop_reason() {
                    return finish(&mut child, RegressionProcessOutcome::Terminated { reason });
                }
                #[cfg(test)]
                let waited = if regression_fault(4) {
                    Err(std::io::Error::other("injected wait failure"))
                } else {
                    regression_observe_exit(&mut child)
                };
                #[cfg(not(test))]
                let waited = regression_observe_exit(&mut child);
                match waited {
                    Ok(Some(status)) => {
                        let outcome = match stop_reason() {
                            Some(reason) => RegressionProcessOutcome::Terminated { reason },
                            None => RegressionProcessOutcome::Exited {
                                code: status.code(),
                            },
                        };
                        return finish(&mut child, outcome);
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(error) => {
                        return finish(
                            &mut child,
                            RegressionProcessOutcome::Unconfirmed {
                                stage: RegressionFailureStage::Wait,
                                error: error.to_string(),
                            },
                        )
                    }
                }
            }
        })
    })();
    RegressionProcessResult {
        process,
        outcome,
        duration_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
    }
}

/// Place each spawned executor in its own dedicated process group before
/// execution, so [`kill_process_tree`] can target the whole group via a
/// negative PGID instead of only the direct child. Deliberate session/process-
/// group breakaway by the executor itself is outside this containment's
/// guarantee — only the group formed at spawn time is covered.
#[cfg(unix)]
mod unix_containment {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    /// `process_group(0)` (stable std API since Rust 1.64) starts the child in
    /// a brand-new process group whose PGID equals the child's own PID — no
    /// unsafe FFI required, unlike the Windows Job Object path.
    pub(super) fn spawn_contained(command: &mut Command) -> std::io::Result<Child> {
        command.process_group(0).spawn()
    }
}

#[cfg(target_os = "windows")]
mod windows_containment {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
    };

    /// Raw Job Object handle, threaded back to the caller so timeout cleanup
    /// can invoke [`terminate_job`] as primary termination and [`close_job`]
    /// once cleanup is fully resolved — never closed early, since
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` would race-kill the child the
    /// moment the last handle closes.
    pub(super) type JobHandle = HANDLE;

    /// Spawn `command` suspended (`CREATE_SUSPENDED`), assign it to a
    /// kill-on-close Job Object, then resume its initial thread only after
    /// assignment succeeds. Any failure (Job creation, spawn, assignment,
    /// initial-thread lookup, resume) terminates and reaps the child —
    /// containment fails closed, never leaving a runnable unconfirmed child.
    /// Returns the Job handle alongside the child; the caller owns its
    /// lifetime (see [`terminate_job`], [`close_job`]).
    pub(super) fn spawn_contained(command: &mut Command) -> std::io::Result<(Child, JobHandle)> {
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        if let Err(e) = set_kill_on_close(job) {
            unsafe { CloseHandle(job) };
            return Err(e);
        }

        let mut child = match command.creation_flags(CREATE_SUSPENDED).spawn() {
            Ok(c) => c,
            Err(e) => {
                unsafe { CloseHandle(job) };
                return Err(e);
            }
        };

        let process_handle = child.as_raw_handle() as HANDLE;
        if unsafe { AssignProcessToJobObject(job, process_handle) } == 0 {
            let e = std::io::Error::last_os_error();
            terminate_and_reap(&mut child);
            unsafe { CloseHandle(job) };
            return Err(e);
        }

        if let Err(e) = resume_initial_thread(child.id()) {
            terminate_and_reap(&mut child);
            unsafe { CloseHandle(job) };
            return Err(e);
        }

        Ok((child, job))
    }

    pub(super) fn spawn_regression(
        command: &mut Command,
        stop_at: Option<std::time::Instant>,
        cleanup_at: Option<std::time::Instant>,
        cancellation: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<
        (Child, super::PrimaryTermination),
        (
            Option<super::RegressionProcessIdentity>,
            super::RegressionProcessOutcome,
        ),
    > {
        use super::{RegressionFailureStage, RegressionProcessOutcome};
        let before_child = |e: std::io::Error| {
            (
                None,
                RegressionProcessOutcome::NotStarted {
                    error: e.to_string(),
                },
            )
        };
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(before_child(std::io::Error::last_os_error()));
        }
        if let Err(e) = set_kill_on_close(job) {
            unsafe { CloseHandle(job) };
            return Err(before_child(e));
        }
        let mut child = match command.creation_flags(CREATE_SUSPENDED).spawn() {
            Ok(child) => child,
            Err(e) => {
                unsafe { CloseHandle(job) };
                return Err(before_child(e));
            }
        };
        let identity = super::regression_identity(child.id());
        #[cfg(test)]
        let assign_fault = super::regression_fault(1);
        #[cfg(not(test))]
        let assign_fault = false;
        let assigned = !assign_fault
            && unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) } != 0;
        let mut stopped = None;
        let failure = if assigned {
            #[cfg(test)]
            let resume_fault = super::regression_fault(2);
            #[cfg(not(test))]
            let resume_fault = false;
            if resume_fault {
                Some(std::io::Error::other("injected resume failure"))
            } else {
                resume_initial_thread_checked(child.id(), &mut || {
                    #[cfg(test)]
                    let forced_cancel = super::regression_fault(16);
                    #[cfg(not(test))]
                    let forced_cancel = false;
                    stopped = if forced_cancel
                        || cancellation
                            .is_some_and(|cancel| cancel.load(std::sync::atomic::Ordering::Acquire))
                    {
                        Some(super::RegressionTerminationReason::Cancelled)
                    } else if stop_at.is_some_and(|deadline| std::time::Instant::now() >= deadline)
                    {
                        Some(super::RegressionTerminationReason::Deadline)
                    } else {
                        None
                    };
                    match stopped {
                        Some(reason) => Err(std::io::Error::other(format!(
                            "regression stopped before resume: {reason:?}"
                        ))),
                        None => Ok(()),
                    }
                })
                .err()
            }
        } else {
            Some(if assign_fault {
                std::io::Error::other("injected assignment failure")
            } else {
                std::io::Error::last_os_error()
            })
        };
        if let Some(error) = failure {
            let _ = child.kill();
            let termination = super::PrimaryTermination::WindowsJob(job);
            let cleanup = if assigned {
                super::regression_cleanup(
                    &mut child,
                    &termination,
                    cleanup_at
                        .unwrap_or_else(|| std::time::Instant::now() + super::CLEANUP_GRACE_PERIOD),
                )
            } else {
                let deadline = cleanup_at
                    .unwrap_or_else(|| std::time::Instant::now() + super::CLEANUP_GRACE_PERIOD);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            break job_empty(job).and_then(|empty| {
                                if empty && std::time::Instant::now() <= deadline {
                                    Ok(())
                                } else {
                                    Err(std::io::Error::other(
                                        "job cleanup was not confirmed within deadline",
                                    ))
                                }
                            })
                        }
                        Err(e) => break Err(e),
                        Ok(None) if std::time::Instant::now() >= deadline => {
                            break Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "child cleanup was not confirmed",
                            ))
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                    }
                }
            };
            let outcome = match cleanup {
                Ok(()) if stopped.is_some() => RegressionProcessOutcome::Terminated {
                    reason: stopped.unwrap_or(super::RegressionTerminationReason::Deadline),
                },
                Ok(()) => RegressionProcessOutcome::NotStarted {
                    error: error.to_string(),
                },
                Err(cleanup) => RegressionProcessOutcome::Unconfirmed {
                    stage: RegressionFailureStage::Cleanup,
                    error: format!("spawn: {error}; cleanup: {cleanup}"),
                },
            };
            return Err((Some(identity), outcome));
        }
        Ok((child, super::PrimaryTermination::WindowsJob(job)))
    }

    pub(super) fn job_empty(job: JobHandle) -> std::io::Result<bool> {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicAccountingInformation, QueryInformationJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        };
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(info.ActiveProcesses == 0)
        }
    }

    /// Primary timeout termination: kill every process in the Job immediately
    /// (does not require closing the handle, unlike relying on kill-on-close).
    /// Best-effort — the caller confirms exit via the child's own wait channel.
    pub(super) fn terminate_job(job: JobHandle) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            TerminateJobObject(job, 1);
        }
    }

    /// Close the Job handle once cleanup (confirmed or unconfirmed) is fully
    /// resolved. Safe to call exactly once, after the caller is done with it.
    pub(super) fn close_job(job: JobHandle) {
        unsafe { CloseHandle(job) };
    }

    fn set_kill_on_close(job: HANDLE) -> std::io::Result<()> {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Terminate and reap `child`, best-effort — used only on a containment
    /// failure path where the child must not be left running or zombied.
    fn terminate_and_reap(child: &mut Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Locate `pid`'s initial (first-created) thread via a ToolHelp snapshot
    /// and resume it. A suspended-launched process has exactly one thread
    /// until it resumes, so the first (and only) `TH32CS_SNAPTHREAD` entry
    /// owned by `pid` is always the right one.
    fn resume_initial_thread(pid: u32) -> std::io::Result<()> {
        resume_initial_thread_checked(pid, &mut || Ok(()))
    }

    fn resume_initial_thread_checked(
        pid: u32,
        before_resume: &mut dyn FnMut() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }

        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut found_tid = None;
        let mut has_entry = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while has_entry {
            if entry.th32OwnerProcessID == pid {
                found_tid = Some(entry.th32ThreadID);
                break;
            }
            has_entry = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        unsafe { CloseHandle(snapshot) };

        let tid = found_tid.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no initial thread found for pid {pid}"),
            )
        })?;

        let thread_handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, tid) };
        if thread_handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        if let Err(error) = before_resume() {
            unsafe { CloseHandle(thread_handle) };
            return Err(error);
        }
        let resumed = unsafe { ResumeThread(thread_handle) };
        unsafe { CloseHandle(thread_handle) };
        if resumed == u32::MAX {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Kill a process tree rooted at `pid`.
fn kill_process_tree(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(unix)]
    {
        // `spawn_contained` placed this child in its own process group with
        // PGID == its PID (`process_group(0)`), so the negative PID targets
        // the whole group — every process the executor spawned, not just the
        // direct child. Deliberate group/session breakaway by the executor is
        // outside this guarantee (see `unix_containment`).
        let pgid = pid as libc::pid_t;
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
    }
}

/// Build the collision-safe log file path:
/// `<log_dir>/<epoch_secs>-<subsec_nanos>-<attempt_seq>-<task>-<phase>-<executor>.log`
///
/// Two attempts sharing the same `task_id`/`phase`/`executor` — even triggered in
/// rapid back-to-back retries — never collide: `attempt_seq` is a per-process
/// monotonic counter that always advances, independent of wall-clock resolution.
fn build_log_path(log_dir: &Path, task_id: &str, phase: &str, executor: &str) -> PathBuf {
    let ts = unique_attempt_token();
    let safe_task = sanitize_log_component(task_id);
    let safe_phase = sanitize_log_component(phase);
    let safe_executor = sanitize_log_component(executor);
    let filename = format!("{ts}-{safe_task}-{safe_phase}-{safe_executor}.log");
    log_dir.join(filename)
}

/// Generate a collision-safe unique token: epoch seconds, sub-second nanoseconds,
/// and a per-process monotonic counter (`AtomicU64`, process-lifetime, starts at 0).
/// The counter alone guarantees uniqueness within one process; across concurrent
/// processes (each counter starts at 0) `subsec_nanos` is the separator. The
/// timestamp components also keep the filename sortable and human-inspectable.
fn unique_attempt_token() -> String {
    static ATTEMPT_COUNTER: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seq = ATTEMPT_COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("{:010}-{:09}-{:06}", now.as_secs(), now.subsec_nanos(), seq)
}

/// Strip line breaks from a value interpolated into a log header field.
///
/// The header is a run of newline-delimited `key: value` lines terminated by the
/// `---STDOUT---` marker, and the evidence reader resolves each key from those
/// lines. A value carrying a raw `\n` injects an extra, caller-chosen header line.
/// That matters most for `session_id`, which is scraped from executor stdout and
/// emitted after `terminal_state`: an embedded newline could otherwise forge a
/// second `terminal_state` line and override the very state the evidence gate
/// exists to establish. Values stay otherwise intact (unlike
/// [`sanitize_log_component`], which is for filename components).
fn sanitize_header_value(value: &str) -> String {
    value.replace(['\n', '\r'], " ")
}

/// Render the optional ` contract=<path> contract_source=<source>` suffix shared
/// by every `Dispatch:` marker line printed from `run.rs` (successful and
/// degraded alike). Empty when `provenance` is `None`, keeping raw/direct
/// dispatch markers byte-compatible with pre-provenance output. Reuses
/// [`sanitize_header_value`] so an embedded `\n`/`\r` in the contract path or
/// source can never forge a second `--- GAL DISPATCH ---` banner or `Dispatch:`
/// line within the printed marker.
pub(crate) fn render_dispatch_marker_suffix(provenance: &Option<ContractProvenance>) -> String {
    match provenance {
        None => String::new(),
        Some(p) => format!(
            " contract={} contract_source={}",
            sanitize_header_value(&p.path.to_string_lossy()),
            sanitize_header_value(&p.source),
        ),
    }
}

/// Render the routed variant of the `Dispatch:` marker suffix: a sanitized
/// ` effort=<value>` field immediately before the existing contract provenance
/// suffix, for pipeline-created dispatches only (`provenance` is `Some`).
/// Compute once after route resolution (an executor entry was found for the
/// phase's role) and reuse it for every later success/degrade marker in that
/// run, so every marker reports the same effort the run actually attempted.
/// Falls back to `(default)` when the route sets no `effort`, matching the
/// OFFLOAD block's `EFFORT` field. Returns the plain (unrouted)
/// [`render_dispatch_marker_suffix`] output when `provenance` is `None`, which
/// keeps raw/direct dispatch and no-routing markers byte-identical: no `effort`
/// field is ever added ahead of a route being resolved. Reuses
/// [`sanitize_header_value`] so an embedded `\n`/`\r` in an (even invalid)
/// routed effort value can never forge a second `Dispatch:` marker line.
pub(crate) fn render_routed_dispatch_marker_suffix(
    effort: Option<&str>,
    provenance: &Option<ContractProvenance>,
) -> String {
    match provenance {
        None => render_dispatch_marker_suffix(provenance),
        Some(p) => {
            let effort_display = match effort {
                Some(e) if !e.is_empty() => sanitize_header_value(e),
                _ => "(default)".to_string(),
            };
            format!(
                " effort={effort_display} contract={} contract_source={}",
                sanitize_header_value(&p.path.to_string_lossy()),
                sanitize_header_value(&p.source),
            )
        }
    }
}

/// Render the optional `contract`/`contract_source` header lines shared by
/// [`write_started_marker`] and [`write_log`]. Returns an empty string when
/// `provenance` is `None`, keeping legacy (raw/direct dispatch) headers
/// byte-compatible with pre-provenance logs.
fn render_contract_header(provenance: &Option<ContractProvenance>) -> String {
    match provenance {
        None => String::new(),
        Some(p) => format!(
            "contract:        {}\ncontract_source: {}\n",
            sanitize_header_value(&p.path.to_string_lossy()),
            sanitize_header_value(&p.source),
        ),
    }
}

fn sanitize_log_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '-',
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Durably write the pre-spawn `started` attempt marker at `path`, before any
/// availability check or process spawn.
///
/// Carries the same header shape as [`write_log`]'s terminal content (so a later
/// consumer parses both with one header reader) but with `terminal_state: started`,
/// no `timestamp_end`/`duration_ms`/`exit_code`/`session_id` yet, and empty
/// stdout/stderr sections. Marker-write failure (e.g. an uncreatable log
/// directory) is propagated to the caller, which must NOT proceed to spawn.
#[cfg(test)]
fn write_started_marker_with_attempt(
    path: &Path,
    cfg: &SpawnConfig,
    start_ts: &str,
    attempt_token: &str,
) -> Result<(), DispatchError> {
    write_started_marker_with_contract(
        path,
        cfg,
        start_ts,
        attempt_token,
        EvidenceContract::V1,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_started_marker_with_contract(
    path: &Path,
    cfg: &SpawnConfig,
    start_ts: &str,
    attempt_token: &str,
    contract: EvidenceContract,
    prompt_sha256: Option<&str>,
    diff_sha256: Option<&str>,
    plan_scope: Option<&Path>,
) -> Result<(), DispatchError> {
    write_started_marker_with_host(
        path,
        cfg,
        start_ts,
        attempt_token,
        contract,
        prompt_sha256,
        diff_sha256,
        plan_scope,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_started_marker_with_host(
    path: &Path,
    cfg: &SpawnConfig,
    start_ts: &str,
    attempt_token: &str,
    contract: EvidenceContract,
    prompt_sha256: Option<&str>,
    diff_sha256: Option<&str>,
    plan_scope: Option<&Path>,
    host: Option<&str>,
) -> Result<(), DispatchError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(DispatchError::LogDirCreate)?;
    }

    let git_branch = sanitize_header_value(&git_current_branch());
    let git_head = sanitize_header_value(&git_head_short());
    let contract_header = render_contract_header(&cfg.contract_provenance);

    let v2_header = if contract == EvidenceContract::V2 {
        format!(
            "evidence_contract: v2\nplan_scope: {}\nprompt_sha256: {}\nspec_sha256: {:x}\ncommit: {}\ndiff_sha256: {}\n",
            plan_scope
                .map(|p| p.to_string_lossy().to_string())
                .or_else(|| cfg
                    .contract_provenance
                    .as_ref()
                    .map(|p| p.path.to_string_lossy().to_string()))
                .unwrap_or_else(|| "unknown".to_string()),
            prompt_sha256.unwrap_or("unknown"),
            Sha256::digest(cfg.spec.as_bytes()),
            git_head_full(&cfg.workdir),
            diff_sha256.unwrap_or("unknown")
        )
    } else {
        String::new()
    };
    let content = format!(
        "GAL-DISPATCH-LOG v1\n\
         timestamp_start: {start_ts}\n\
         attempt_id:       {attempt_token}\n\
         timestamp_end:   \n\
         duration_ms:     \n\
         executor:        {executor}\n\
         {host_header}\
         phase:           {phase}\n\
         task_id:         {task_id}\n\
         git_branch:      {git_branch}\n\
         git_head:        {git_head}\n\
         exit_code:       none\n\
         actual_model:    {model}\n\
         {v2_header}\
         {contract_header}\
         terminal_state:  started\n\
         session_id:      none\n\
         ---STDOUT---\n\
         \n\
         ---STDERR---\n\
         \n",
        executor = sanitize_header_value(&cfg.executor),
        phase = sanitize_header_value(&cfg.phase),
        task_id = sanitize_header_value(&cfg.task_id),
        model = sanitize_header_value(&cfg.actual_model),
        attempt_token = sanitize_header_value(attempt_token),
        host_header = host
            .map(|v| format!("host: {}\n", sanitize_header_value(v)))
            .unwrap_or_default(),
    );

    std::fs::write(path, &content).map_err(DispatchError::LogWrite)?;
    Ok(())
}

/// Publish the common v1 log header for a host-subagent transaction. Keeping
/// this beside the routed header writer ensures host values use the same
/// sanitization and field layout.
pub(crate) fn host_attempt_log_header(
    state: &crate::host_attempt_state::HostAttemptState,
    terminal_state: &str,
    session_id: Option<&str>,
) -> String {
    let host = sanitize_header_value(&state.host);
    let attempt = sanitize_header_value(&state.attempt_id);
    let phase = sanitize_header_value(&state.phase);
    let task = sanitize_header_value(&state.task);
    let branch = sanitize_header_value(&git_current_branch());
    let head = sanitize_header_value(&git_head_short());
    let session = sanitize_header_value(session_id.unwrap_or("none"));
    format!(
        "GAL-DISPATCH-LOG v1\ntimestamp_start: {}\nattempt_id:       {}\ntimestamp_end:   \nduration_ms:     \nexecutor:        host-subagent\nhost: {}\nphase:           {}\ntask_id:         {}\ngit_branch:      {}\ngit_head:        {}\nexit_code:       none\ntier:            {}\ntier_source:     {}\nmodel_policy_reason: {}\nactual_model:    {}\nactual_effort:   {}\nmodel_tier_applied: {}\nterminal_state:  {}\nsession_id:      {}\n---STDOUT---\n\n---STDERR---\n\n",
        sanitize_header_value(&state.started_at),
        attempt,
        host,
        phase,
        task,
        branch,
        head,
        sanitize_header_value(state.tier.as_deref().unwrap_or("unknown")),
        sanitize_header_value(state.tier_source.as_deref().unwrap_or("unknown")),
        sanitize_header_value(state.override_reason.as_deref().unwrap_or("none")),
        sanitize_header_value(state.observed_model.as_deref().unwrap_or("none")),
        sanitize_header_value(state.observed_effort.as_deref().unwrap_or("none")),
        if state.policy_applied { "yes" } else { "no" },
        sanitize_header_value(terminal_state),
        session
    )
}

fn working_tree_diff_sha256(workdir: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["diff", "--binary", "HEAD"])
        .current_dir(workdir)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(format!("{:x}", Sha256::digest(output.stdout)))
}

pub fn process_birth_identity(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let tail = stat.rsplit_once(')')?.1;
        return tail.split_whitespace().nth(19).map(str::to_owned);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = pid;
        None
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

fn git_head_full(workdir: &Path) -> String {
    Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(workdir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_string())
}

/// One observation for a launched attempt whose executor has no usage capability.
///
/// Every counter and the cost are unsupported under the same reason, so no metric reads as zero.
fn unsupported_observation(executor: &str, reason: &str) -> UsageObservation {
    let tokens = TokenUsage {
        input: executors::unsupported_token(reason),
        output: executors::unsupported_token(reason),
        cached_input: executors::unsupported_token(reason),
        cache_write: executors::unsupported_token(reason),
        reasoning: executors::unsupported_token(reason),
        other: executors::unsupported_token(reason),
    };
    executors::scoped_observation(
        executor,
        "unsupported",
        tokens,
        executors::unsupported_cost(reason),
        ModelRecord::default(),
    )
}

/// Versioned usage extension of the executor log.
///
/// A launched attempt always writes it. A mapped capability writes its native observations. An
/// unsupported capability writes one observation for `executor` with every metric unsupported.
/// An attempt that never launched writes nothing, so its logs keep their earlier bytes. A
/// serialization failure is written as text rather than dropped.
fn usage_log_block(usage: &DispatchUsage, executor: &str) -> String {
    let launched = usage.collection != UsageCollection::NotAttempted;
    let (source_version, observations) = match &usage.native.capability {
        UsageCapability::Mapped { source_version } => (
            *source_version,
            serde_json::to_string(&usage.native.observations),
        ),
        UsageCapability::Unsupported { reason } if launched => (
            "unsupported",
            serde_json::to_string(&[unsupported_observation(executor, reason)]),
        ),
        UsageCapability::Unsupported { .. } => return String::new(),
    };
    let collection = match &usage.collection {
        UsageCollection::Complete => "complete".to_owned(),
        UsageCollection::Partial { reason } => {
            format!("partial: {}", sanitize_header_value(reason))
        }
        UsageCollection::NotAttempted => "not-attempted".to_owned(),
    };
    let observations =
        observations.unwrap_or_else(|error| format!("serialization failed: {error}"));
    let evidence = usage.evidence_id.as_deref().unwrap_or("none");
    let elapsed = usage.elapsed.map_or_else(
        || "none".to_owned(),
        |elapsed| elapsed.as_millis().to_string(),
    );
    format!(
        "usage_extension:  v1\n\
         usage_source:     {source_version}\n\
         usage_collection: {collection}\n\
         usage_evidence:   {evidence}\n\
         usage_elapsed_ms: {elapsed}\n\
         usage_observations: {observations}\n"
    )
}

/// Write the durable executor log file.
#[cfg(test)]
fn write_log(
    path: &Path,
    cfg: &SpawnConfig,
    start_ts: &str,
    end_ts: &str,
    duration_ms: u64,
    result: &DispatchResult,
) -> Result<(), DispatchError> {
    write_log_with_attempt(
        path,
        cfg,
        LogTiming {
            start_ts,
            end_ts,
            duration_ms,
            attempt_token: "legacy",
        },
        result,
    )
}

fn write_log_with_attempt(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
) -> Result<(), DispatchError> {
    write_log_with_attempt_and_replace(path, cfg, timing, result, |temporary, destination| {
        std::fs::rename(temporary, destination)
    })
}

fn write_log_with_attempt_and_replace<F>(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
    replace: F,
) -> Result<(), DispatchError>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    write_log_with_attempt_and_replace_headers(path, cfg, timing, result, "", replace)
}

fn write_log_with_attempt_and_replace_headers<F>(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
    evidence_header: &str,
    replace: F,
) -> Result<(), DispatchError>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    write_log_with_host(path, cfg, timing, result, evidence_header, None, replace)
}

fn write_log_with_host<F>(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
    evidence_header: &str,
    host: Option<&str>,
    replace: F,
) -> Result<(), DispatchError>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(DispatchError::LogDirCreate)?;
    }

    let git_branch = git_current_branch();
    let git_head = git_head_short();
    let exit_str = result
        .exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "none".to_string());
    let session_str = sanitize_header_value(result.session_id.as_deref().unwrap_or("none"));
    let git_branch = sanitize_header_value(&git_branch);
    let git_head = sanitize_header_value(&git_head);
    let contract_header = render_contract_header(&cfg.contract_provenance);
    let attempt_header = format!(
        "attempt_id:       {}\n",
        sanitize_header_value(timing.attempt_token)
    );
    let usage_block = usage_log_block(&result.usage, &cfg.executor);

    let content = format!(
        "GAL-DISPATCH-LOG v1\n\
         {attempt_header}\
         timestamp_start: {start_ts}\n\
         timestamp_end:   {end_ts}\n\
         duration_ms:     {duration_ms}\n\
         executor:        {executor}\n\
         {host_header}\
         phase:           {phase}\n\
         task_id:         {task_id}\n\
         git_branch:      {git_branch}\n\
         git_head:        {git_head}\n\
         exit_code:       {exit_str}\n\
         actual_model:    {model}\n\
         {evidence_header}\
         {contract_header}\
         terminal_state:  {state}\n\
         session_id:      {session_str}\n\
         {usage_block}\
         ---STDOUT---\n\
         {stdout}\n\
         ---STDERR---\n\
         {stderr}\n",
        usage_block = usage_block,
        executor = sanitize_header_value(&cfg.executor),
        phase = sanitize_header_value(&cfg.phase),
        task_id = sanitize_header_value(&cfg.task_id),
        model = sanitize_header_value(&cfg.actual_model),
        state = result.terminal_state,
        stdout = result.stdout,
        stderr = result.stderr,
        start_ts = timing.start_ts,
        end_ts = timing.end_ts,
        duration_ms = timing.duration_ms,
        host_header = host
            .map(|v| format!("host: {}\n", sanitize_header_value(v)))
            .unwrap_or_default(),
    );

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp_path = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut temp = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(DispatchError::LogWrite)?;
    if let Err(error) = temp
        .write_all(content.as_bytes())
        .and_then(|_| temp.sync_all())
    {
        drop(temp);
        let _ = std::fs::remove_file(&temp_path);
        return Err(DispatchError::LogWrite(error));
    }
    drop(temp);
    if let Err(error) = replace(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(DispatchError::LogWrite(error));
    }
    Ok(())
}

/// Generic session id extractor for use in the durable log header.
///
/// Tries JSON field extraction first (covers claude, opencode, copilot whose stdout
/// is a JSON object or NDJSON stream), then falls back to a UUID-shape scan.
/// Tool-specific adapters may further refine this for the `Dispatch:` marker.
fn extract_session_id_generic(stdout: &str) -> Option<String> {
    // Pass 1: Try to parse each line as JSON and look for known session id field names.
    // This covers: claude (`session_id`), opencode (`sessionID`), copilot (`result.sessionId`),
    // codex (`thread_id`) in a unified way so the log header gets the correct id.
    const JSON_FIELDS: &[&str] = &["session_id", "sessionID", "sessionId", "thread_id"];
    for line in stdout.lines() {
        let line = line.trim();
        if !line.is_empty() && line.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                for &field in JSON_FIELDS {
                    if let Some(id) = v.get(field).and_then(|f| f.as_str()) {
                        if !id.is_empty() {
                            return Some(id.to_string());
                        }
                    }
                }
                if let Some(id) = v
                    .get("result")
                    .and_then(|r| r.get("sessionId"))
                    .and_then(|f| f.as_str())
                {
                    if !id.is_empty() {
                        return Some(id.to_string());
                    }
                }
            }
        }
    }

    // Pass 2: UUID-shape token scan (fallback for tools whose output is plain text).
    for word in stdout.split_whitespace() {
        let w = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        if looks_like_uuid(w) {
            return Some(w.to_string());
        }
    }
    None
}

fn looks_like_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[3].len() == 4
        && parts[4].len() == 12
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn utc_now_iso8601() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("epoch+{secs}s") // placeholder until chrono is added
}

fn git_current_branch() -> String {
    Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn git_head_short() -> String {
    Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(all(test, target_os = "windows"))]
mod windows_containment_tests {
    use super::windows_containment::{close_job, spawn_contained};
    use std::process::{Command, Stdio};

    fn cmd(args: &[&str]) -> Command {
        let mut c = Command::new("cmd");
        c.arg("/C")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    #[test]
    fn contained_child_runs_to_completion_with_correct_exit_code() {
        let (mut child, job) = spawn_contained(&mut cmd(&["exit", "0"])).unwrap();
        let status = child.wait().unwrap();
        close_job(job);
        assert!(status.success());
    }

    #[test]
    fn contained_child_preserves_nonzero_exit_code() {
        let (mut child, job) = spawn_contained(&mut cmd(&["exit", "7"])).unwrap();
        let status = child.wait().unwrap();
        close_job(job);
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn contained_child_preserves_stdout() {
        let (mut child, job) = spawn_contained(&mut cmd(&["echo", "contained-hello"])).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut out).unwrap();
        let status = child.wait().unwrap();
        close_job(job);
        assert!(status.success());
        assert!(out.contains("contained-hello"));
    }

    #[test]
    fn spawn_failure_on_nonexistent_executable_returns_err_and_leaves_no_child() {
        let mut c = Command::new("gal-dispatch-nonexistent-executable-xyz-12345");
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        assert!(spawn_contained(&mut c).is_err());
    }
}

#[cfg(all(test, unix))]
mod unix_containment_tests {
    use super::unix_containment::spawn_contained;
    use std::process::{Command, Stdio};

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    #[test]
    fn contained_child_runs_to_completion_with_correct_exit_code() {
        let mut child = spawn_contained(&mut sh("exit 0")).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success());
    }

    #[test]
    fn contained_child_preserves_nonzero_exit_code() {
        let mut child = spawn_contained(&mut sh("exit 7")).unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn contained_child_preserves_stdout() {
        let mut child = spawn_contained(&mut sh("echo contained-hello")).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut out).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success());
        assert!(out.contains("contained-hello"));
    }

    #[test]
    fn contained_child_is_the_leader_of_its_own_process_group() {
        // process_group(0) starts a new group whose PGID equals the child's
        // own PID — verify that invariant directly via `sh -c 'echo $$'`
        // (the shell's own PID, which is also the PGID leader by construction).
        let mut child = spawn_contained(&mut sh("echo $$")).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut out).unwrap();
        child.wait().unwrap();
        let reported_pid: u32 = out.trim().parse().expect("pid line");
        assert_eq!(reported_pid, child.id());
    }

    #[test]
    fn kill_process_tree_kills_the_whole_group_not_just_the_direct_child() {
        // Spawn a shell that backgrounds a long-running child and sleeps
        // itself; kill_process_tree targets the negative PGID, so the
        // backgrounded grandchild must die too, not just the shell.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let marker = std::env::temp_dir().join(format!(
            "gal-dispatch-pgroup-test-{}-{nanos}",
            std::process::id(),
        ));
        let script = format!(
            "(sleep 30 && touch {marker:?}) & sleep 30",
            marker = marker.display()
        );
        let mut child = spawn_contained(&mut sh(&script)).unwrap();
        let pid = child.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        super::kill_process_tree(pid);
        let _ = child.wait();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(
            !marker.exists(),
            "backgrounded grandchild ran to completion (touched the marker) — \
             kill_process_tree did not reach the whole process group"
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cargo_target_dir_text_converts_drive_verbatim_path() {
        assert_eq!(
            super::plain_windows_path_text(r"\\?\C:\Code\repo"),
            r"C:\Code\repo"
        );
    }

    #[test]
    fn cargo_target_dir_text_converts_verbatim_unc_path() {
        assert_eq!(
            super::plain_windows_path_text(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
    }

    #[test]
    fn cargo_target_dir_text_keeps_plain_absolute_paths() {
        assert_eq!(
            super::plain_windows_path_text(r"C:\Code\repo"),
            r"C:\Code\repo"
        );
        assert_eq!(
            super::plain_windows_path_text("/home/u/repo"),
            "/home/u/repo"
        );
    }

    #[cfg(windows)]
    #[test]
    fn cargo_target_dir_command_env_is_plain_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new("cmd");
        let prompt = std::path::Path::new(".dev/plans/feat-one.prompt.md");
        super::apply_routed_cargo_target_dir(&mut command, dir.path(), prompt);
        let value = routed_target_dir_value(&command).unwrap();
        assert!(!value.starts_with(r"\\?\"), "{value}");
        assert!(std::path::Path::new(&value).is_absolute(), "{value}");
        let expected =
            super::plan_slot_cargo_target_dir(dir.path(), "feat-one", 0, &std::env::temp_dir());
        assert_eq!(std::path::PathBuf::from(&value), expected);
    }

    fn routed_target_dir_value(command: &std::process::Command) -> Option<String> {
        command
            .get_envs()
            .find(|(key, _)| *key == "CARGO_TARGET_DIR")
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
    }

    fn write_slot_pointer_file(workdir: &std::path::Path, scope: &str, text: &str) {
        let scope_dir = workdir.join(".dev/pipeline").join(scope);
        std::fs::create_dir_all(&scope_dir).unwrap();
        std::fs::write(scope_dir.join("test-slot.current.json"), text).unwrap();
    }

    #[test]
    fn routed_shared_target_follows_the_pointer_slot() {
        let dir = tempfile::tempdir().unwrap();
        write_slot_pointer_file(dir.path(), "feat-one", r#"{"slot":1}"#);
        let mut command = std::process::Command::new("cmd");
        let prompt = std::path::Path::new(".dev/plans/feat-one.prompt.md");
        super::apply_routed_cargo_target_dir(&mut command, dir.path(), prompt);
        let value = routed_target_dir_value(&command).unwrap();
        let expected =
            super::plan_slot_cargo_target_dir(dir.path(), "feat-one", 1, &std::env::temp_dir());
        assert_eq!(std::path::PathBuf::from(&value), expected);
        assert!(value.ends_with("cargo-target-head"), "{value}");
        assert!(!value.contains(".cargo-target"), "{value}");
    }

    #[test]
    fn routed_shared_target_uses_slot_zero_for_a_missing_or_unparsable_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = std::path::Path::new(".dev/plans/feat-one.md");
        let mut missing = std::process::Command::new("cmd");
        super::apply_routed_cargo_target_dir(&mut missing, dir.path(), prompt);
        let value = routed_target_dir_value(&missing).unwrap();
        assert!(value.ends_with("cargo-target-base"), "{value}");
        for text in ["not json", r#"{"slot":"1"}"#, r#"{"slot":7}"#, "{}"] {
            write_slot_pointer_file(dir.path(), "feat-one", text);
            let mut command = std::process::Command::new("cmd");
            super::apply_routed_cargo_target_dir(&mut command, dir.path(), prompt);
            assert_eq!(
                routed_target_dir_value(&command),
                Some(value.clone()),
                "{text}"
            );
        }
    }

    #[test]
    fn routed_shared_target_is_not_injected_for_a_refused_scope() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".hidden.prompt.md", "12345678.prompt.md", ".md"] {
            let mut command = std::process::Command::new("cmd");
            let prompt = std::path::Path::new(".dev/plans").join(name);
            super::apply_routed_cargo_target_dir(&mut command, dir.path(), &prompt);
            assert_eq!(routed_target_dir_value(&command), None, "{name}");
        }
    }

    #[test]
    fn routed_shared_target_scope_sanitizes_slugs_and_accepts_md_sources() {
        let from_prompt = std::path::Path::new(".dev/plans/feat one!.prompt.md");
        let from_source = std::path::Path::new(".dev/plans/feat one!.md");
        assert_eq!(
            super::plan_scope_from_prompt(from_prompt).unwrap(),
            "feat-one"
        );
        assert_eq!(
            super::plan_scope_from_prompt(from_prompt),
            super::plan_scope_from_prompt(from_source)
        );
        assert_eq!(super::sanitize_scope_component("..."), "unknown-plan");
        assert_eq!(super::sanitize_scope_component(""), "unknown-plan");
        assert_eq!(super::sanitize_scope_component("a/b c"), "a-b-c");
    }

    #[test]
    fn routed_shared_target_slot_path_uses_plain_names_and_moves_long_roots_to_temp() {
        let root = std::path::PathBuf::from("/").join("w".repeat(150));
        let temp = std::path::Path::new("/tmp");
        let base = super::plan_slot_cargo_target_dir(&root, "feat-one", 0, temp);
        let head = super::plan_slot_cargo_target_dir(&root, "feat-one", 1, temp);
        assert!(base.starts_with(temp.join("gal-t")));
        assert_ne!(base, head);
        assert_eq!(base.file_name().unwrap().len(), 16);
        let short = std::path::PathBuf::from("/r");
        assert_eq!(
            super::plan_slot_cargo_target_dir(&short, "feat-one", 1, temp),
            short.join(".dev/pipeline/feat-one/cargo-target-head")
        );
    }

    #[test]
    fn attempt_context_keeps_the_resolved_route_and_its_digest_together() {
        let request = crate::routing::OneShotRouteRequest {
            executor: Some("codex".into()),
            model: Some("one-shot-model".into()),
            ..Default::default()
        };
        let binding = match crate::routing::resolve_one_shot_route(
            &request,
            &crate::routing::RoutingTable::default(),
            None,
        )
        .unwrap()
        {
            crate::routing::ResolvedOneShotRoute::Routed(binding) => binding,
            crate::routing::ResolvedOneShotRoute::Host(_) => unreachable!(),
        };
        let digest = binding.digest().to_owned();
        let context = super::AttemptContext::default().with_routed_binding(binding.clone());
        assert_eq!(context.route_digest.as_deref(), Some(digest.as_str()));
        assert_eq!(
            context
                .one_shot_route
                .as_ref()
                .map(|route| route.route().model.as_str()),
            Some("one-shot-model")
        );
    }

    use super::*;
    use tempfile::TempDir;

    #[test]
    fn attempt_argv_keeps_json_when_no_supported_claude_cli_runs() {
        let json_argv = vec![
            "-p".to_owned(),
            "--output-format".to_owned(),
            "json".to_owned(),
        ];
        let missing = Path::new("definitely-missing-executable-for-attempt-argv");
        assert_eq!(attempt_argv("codex", missing, &json_argv), json_argv);
        assert_eq!(attempt_argv("claude", missing, &json_argv), json_argv);
    }

    fn test_config(
        tmp: &TempDir,
        executor: &str,
        args: Vec<&str>,
        spec: &str,
        timeout_secs: u64,
    ) -> SpawnConfig {
        let phase = match spec {
            "implement" | "audit" | "test" | "review" => spec.to_string(),
            _ => "implement".to_string(),
        };
        SpawnConfig {
            executor: executor.to_string(),
            executor_args: args.iter().map(|s| s.to_string()).collect(),
            spec: spec.to_string(),
            workdir: tmp.path().to_path_buf(),
            timeout_secs,
            task_id: "T-TEST".to_string(),
            phase,
            actual_model: "test-model".to_string(),
            log_dir: SpawnConfig::default_log_dir(tmp.path()),
            receipt_path: None,
            contract_provenance: None,
        }
    }

    fn receipt_writer_args(path: &Path, content: &str) -> Vec<String> {
        #[cfg(target_os = "windows")]
        {
            vec![
                "/C".to_string(),
                format!("echo {content}>{}", path.display()),
            ]
        }
        #[cfg(not(target_os = "windows"))]
        {
            vec![
                "-c".to_string(),
                format!("printf '%s' '{content}' > '{}'", path.display()),
            ]
        }
    }

    #[test]
    fn host_attempt_lease_reattach_checks_owner_and_missing_lock() {
        let tmp = TempDir::new().unwrap();
        let prompt = tmp.path().join("prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        let mut prompt_lease =
            acquire_prompt_writer_lease(tmp.path(), &prompt, None, "attempt_abc").unwrap();
        assert!(PromptWriterLease::reattach(tmp.path(), &prompt, "attempt_abc").is_ok());
        assert!(matches!(
            PromptWriterLease::reattach(tmp.path(), &prompt, "wrong"),
            Err(DispatchError::LeaseOwnerMismatch)
        ));
        let receipt = PathBuf::from(".dev/pipeline/custom.receipt.md");
        let lease = prepare_receipt_path_with_owner(tmp.path(), &receipt, "attempt_abc").unwrap();
        assert!(PreparedReceipt::reattach(tmp.path(), &receipt, "attempt_abc").is_ok());
        assert!(matches!(
            PreparedReceipt::reattach(tmp.path(), &receipt, "wrong"),
            Err(DispatchError::LeaseOwnerMismatch)
        ));
        prompt_lease.release_confirmed().unwrap();
        assert!(matches!(
            PromptWriterLease::reattach(tmp.path(), &prompt, "attempt_abc"),
            Err(DispatchError::LeaseMissing)
        ));
        drop(lease);
        assert!(matches!(
            PreparedReceipt::reattach(tmp.path(), &receipt, "attempt_abc"),
            Err(DispatchError::LeaseMissing)
        ));
    }

    #[test]
    fn host_attempt_headers_support_optional_sanitized_host_in_started_and_terminal_logs() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(&tmp, "test", vec![], "implement", 1);
        for (host, expected) in [
            (None, None),
            (Some("claude\nsmuggled"), Some("host: claude smuggled")),
        ] {
            let started = tmp
                .path()
                .join(format!("started-{}.log", expected.is_some()));
            write_started_marker_with_host(
                &started,
                &cfg,
                "now",
                "attempt_x",
                EvidenceContract::V1,
                None,
                None,
                None,
                host,
            )
            .unwrap();
            let started_text = std::fs::read_to_string(started).unwrap();
            if let Some(value) = expected {
                assert!(started_text.contains(&format!("executor:        test\n{value}\nphase:")));
            } else {
                assert!(!started_text.contains("host:"));
            }

            let terminal = tmp
                .path()
                .join(format!("terminal-{}.log", expected.is_some()));
            let result = DispatchResult {
                terminal_state: TerminalState::Completed,
                log_path: terminal.clone(),
                session_id: None,
                exit_code: Some(0),
                duration_ms: 1,
                stdout: String::new(),
                stderr: String::new(),
                usage: DispatchUsage::not_attempted(),
                quota: DispatchQuota::NotAttempted,
            };
            write_log_with_host(
                &terminal,
                &cfg,
                LogTiming {
                    start_ts: "now",
                    end_ts: "now",
                    duration_ms: 1,
                    attempt_token: "attempt_x",
                },
                &result,
                "",
                host,
                |a, b| std::fs::rename(a, b),
            )
            .unwrap();
            let terminal_text = std::fs::read_to_string(terminal).unwrap();
            if let Some(value) = expected {
                assert!(terminal_text.contains(&format!("executor:        test\n{value}\nphase:")));
            } else {
                assert!(!terminal_text.contains("host:"));
            }
        }
    }

    #[test]
    fn absolute_existing_executable_is_available() {
        let exe = std::env::current_exe().unwrap();
        assert!(is_available(exe.to_str().unwrap()));
    }

    #[test]
    fn log_path_sanitizes_absolute_executor_path() {
        let tmp = TempDir::new().unwrap();
        let path = build_log_path(
            tmp.path(),
            "T-TEST",
            "implement",
            r"C:\Program Files\Git\bin\sh.exe",
        );
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(file_name.ends_with("T-TEST-implement-C--Program-Files-Git-bin-sh.exe.log"));
        assert!(!file_name.contains('\\'));
        assert_eq!(file_name.matches(':').count(), 0);
    }

    #[test]
    fn echo_exits_zero_gives_completed() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "hello"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo hello"]);

        let cfg = test_config(&tmp, exe, args, "spec", 30);
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::Completed,
            "exit-0 process should give Completed before write-back check"
        );
        assert!(result.exit_code == Some(0));
    }

    #[test]
    fn non_zero_exit_gives_disconnected_partial() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "exit", "1"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "exit 1"]);

        let cfg = test_config(&tmp, exe, args, "spec", 30);
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(result.terminal_state, TerminalState::DisconnectedPartial);
    }

    #[test]
    fn missing_executor_gives_unavailable() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(&tmp, "nonexistent-executor-xyz-12345", vec![], "spec", 30);
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(result.terminal_state, TerminalState::Unavailable);
    }

    #[test]
    #[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
    fn timeout_gives_timeout_state() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sleep", vec!["60"]);

        let cfg = test_config(&tmp, exe, args, "spec", 1);
        let result = spawn_executor(&cfg).unwrap();
        // A timeout now classifies by whether output was seen before the kill;
        // either timeout-* variant is a valid timeout outcome (ping's first
        // reply vs the 1s deadline is a race, so accept both).
        assert!(
            matches!(
                result.terminal_state,
                TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
            ),
            "expected a timeout-* state, got {:?}",
            result.terminal_state
        );
    }

    // Timeout cleanup must return within a bounded wall-clock ceiling — never
    // hang indefinitely joining drain threads on an unconfirmed exit.
    #[test]
    #[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
    fn timeout_cleanup_returns_within_bounded_wall_clock() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sleep", vec!["60"]);

        let timeout_secs = 1;
        let cfg = test_config(&tmp, exe, args, "spec", timeout_secs);
        let start = std::time::Instant::now();
        let result = spawn_executor(&cfg).unwrap();
        let elapsed = start.elapsed();

        // Theoretical worst case: timeout_secs + primary grace period +
        // Windows-only fallback grace period, plus generous scheduling slack.
        let ceiling =
            Duration::from_secs(timeout_secs) + 2 * CLEANUP_GRACE_PERIOD + Duration::from_secs(5);
        assert!(
            elapsed < ceiling,
            "timeout cleanup took {elapsed:?}, expected under {ceiling:?} — \
             a hang here means cleanup is waiting unboundedly on drains/exit"
        );
        assert!(
            matches!(
                result.terminal_state,
                TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
            ),
            "expected a timeout-* state (confirmed-exit path), got {:?}",
            result.terminal_state
        );
    }

    // A multi-megabyte spec, delivered to a child that never reads stdin,
    // must not block the timeout clock — the stdin writer thread may sit
    // blocked on `write_all` forever (until the child is killed and its
    // stdin pipe closes), but the main dispatch path must never wait on it.
    #[test]
    #[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
    fn large_spec_to_child_that_never_reads_stdin_does_not_block_timeout() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sleep", vec!["60"]);

        // Several MB — comfortably past any platform's default pipe buffer
        // (commonly 64 KB), so a synchronous write would have blocked.
        let big_spec = "x".repeat(8 * 1024 * 1024);
        let timeout_secs = 1;
        let cfg = test_config(&tmp, exe, args, &big_spec, timeout_secs);
        let result = spawn_executor(&cfg).unwrap();

        // No wall-clock bound here: setup hashes the 8 MB spec before the
        // timeout clock starts, and under load that alone can take seconds.
        // The terminal state is the load-independent oracle. If the stdin
        // write blocked the main path, the clock could only start after the
        // child exited on its own, and the run would end with an exit status
        // instead of a timeout-* state.
        assert!(
            matches!(
                result.terminal_state,
                TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
            ),
            "expected a timeout-* state; any other state means the stdin \
             writer blocked the timeout clock: {:?}",
            result.terminal_state
        );
        // The child never reads stdin, so the writer cannot have delivered
        // the whole spec. This proves the blocked-writer case really ran.
        assert!(
            !result.stderr.contains("stdin_delivery=complete"),
            "the stdin writer must still be blocked or failed at timeout, got: {}",
            result.stderr
        );
        assert!(
            result.stderr.contains("spec_bytes=8388608"),
            "expected spec_bytes in timeout evidence, got: {}",
            result.stderr
        );
        assert!(
            result.stderr.contains("stdin_delivery="),
            "expected stdin_delivery in timeout evidence, got: {}",
            result.stderr
        );
    }

    // Timeout evidence must state only what was observed — never an
    // unproven interactive-prompt/hang diagnosis — while keeping the stable
    // `timeout-no-output` compatibility token.
    #[test]
    #[cfg_attr(not(target_os = "windows"), ignore)] // Windows-first; Unix needs setsid for clean process group
    fn timeout_reason_is_observation_only() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sleep", vec!["60"]);

        let cfg = test_config(&tmp, exe, args, "spec", 1);
        let result = spawn_executor(&cfg).unwrap();

        assert!(
            matches!(
                result.terminal_state,
                TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
            ),
            "expected a timeout-* state, got {:?}",
            result.terminal_state
        );
        // The stable compatibility token is still produced by `as_str()`.
        assert!(
            result.terminal_state.as_str() == "timeout-no-output"
                || result.terminal_state.as_str() == "timeout-midrun"
        );
        let lower = result.stderr.to_ascii_lowercase();
        assert!(
            !lower.contains("interactive") && !lower.contains("prompt") && !lower.contains("hung"),
            "timeout reason must be observation-only, got: {}",
            result.stderr
        );
        assert!(
            result.stderr.contains("stdin_delivery=") && result.stderr.contains("spec_bytes="),
            "expected observed stdin_delivery/spec_bytes evidence, got: {}",
            result.stderr
        );
    }

    #[test]
    fn log_header_is_complete() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "hello"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo hello"]);

        let cfg = test_config(&tmp, exe, args, "my-spec", 30);
        let result = spawn_executor(&cfg).unwrap();

        let log_content = std::fs::read_to_string(&result.log_path).unwrap();
        assert!(
            log_content.contains("GAL-DISPATCH-LOG v1"),
            "missing log header"
        );
        assert!(
            log_content.contains("timestamp_start:"),
            "missing timestamp_start"
        );
        assert!(
            log_content.contains("timestamp_end:"),
            "missing timestamp_end"
        );
        assert!(log_content.contains("duration_ms:"), "missing duration_ms");
        assert!(log_content.contains("executor:"), "missing executor");
        assert!(log_content.contains("phase:"), "missing phase");
        assert!(log_content.contains("task_id:"), "missing task_id");
        assert!(log_content.contains("git_branch:"), "missing git_branch");
        assert!(log_content.contains("git_head:"), "missing git_head");
        assert!(log_content.contains("exit_code:"), "missing exit_code");
        assert!(
            log_content.contains("actual_model:"),
            "missing actual_model"
        );
        assert!(
            log_content.contains("terminal_state:"),
            "missing terminal_state"
        );
        assert!(log_content.contains("session_id:"), "missing session_id");
        assert!(
            log_content.contains("---STDOUT---"),
            "missing STDOUT section"
        );
        assert!(
            log_content.contains("---STDERR---"),
            "missing STDERR section"
        );
    }

    #[test]
    fn terminal_state_strings_are_correct() {
        assert_eq!(TerminalState::Completed.as_str(), "completed");
        assert_eq!(TerminalState::NoReceipt.as_str(), "no-receipt");
        assert_eq!(TerminalState::WorkdirEscape.as_str(), "workdir-escape");
        assert_eq!(TerminalState::Timeout.as_str(), "timeout");
        assert_eq!(
            TerminalState::DisconnectedPartial.as_str(),
            "disconnected-partial"
        );
        assert_eq!(TerminalState::Unavailable.as_str(), "unavailable");
    }

    #[test]
    fn uuid_detection_works() {
        assert!(looks_like_uuid("f5c9f450-c44d-41ba-9e7e-e0bfcb19e105"));
        assert!(!looks_like_uuid("not-a-uuid"));
        assert!(!looks_like_uuid("too-short-1234"));
        assert!(!looks_like_uuid(""));
    }

    #[test]
    fn receipt_present_and_nonempty_gives_completed() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp
            .path()
            .join(".dev")
            .join("pipeline")
            .join("receipts")
            .join("receipt.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "stale receipt").unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.executor_args = receipt_writer_args(&receipt, "written-by-current-executor");
        cfg.receipt_path = Some(receipt.clone());
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::Completed,
            "exit-0 + non-empty receipt file should give Completed"
        );
        assert_eq!(
            std::fs::read_to_string(receipt).unwrap().trim(),
            "written-by-current-executor"
        );
    }

    #[test]
    fn stale_managed_receipt_without_current_write_gives_no_receipt() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp
            .path()
            .join(".dev/pipeline/plan-fixture/stale-managed.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "stale").unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.receipt_path = Some(receipt.clone());
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(result.terminal_state, TerminalState::NoReceipt);
        assert!(
            !receipt.exists(),
            "stale managed receipt must be invalidated"
        );
    }

    #[test]
    fn tp_02_local_direct_child_receipt_is_invalidated() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp.path().join(".dev/pipeline/direct.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "stale").unwrap();

        let prepared = prepare_receipt_path(tmp.path(), &receipt).unwrap();
        assert!(!receipt.exists());
        drop(prepared);
    }

    #[test]
    fn tp_02_local_non_receipt_under_pipeline_fails_closed() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join(".dev/pipeline/metadata.log");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "user-owned").unwrap();

        let error = match prepare_receipt_path(tmp.path(), &path) {
            Ok(_) => panic!("non-receipt path must fail closed"),
            Err(error) => error,
        };
        assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "user-owned");
    }

    #[test]
    fn preexisting_external_receipt_fails_closed_without_deletion() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp.path().join("external-receipt.txt");
        std::fs::write(&receipt, "user-owned").unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.receipt_path = Some(receipt.clone());
        let error = spawn_executor(&cfg).unwrap_err();
        assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
        assert_eq!(std::fs::read_to_string(receipt).unwrap(), "user-owned");
    }

    #[test]
    fn absent_external_receipt_can_be_written_by_current_executor() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp.path().join("new-external-receipt.txt");

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.executor_args = receipt_writer_args(&receipt, "current");
        cfg.receipt_path = Some(receipt);
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(result.terminal_state, TerminalState::Completed);
    }

    #[test]
    fn traversal_to_preexisting_external_receipt_fails_closed() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp.path().join("outside.txt");
        std::fs::write(&receipt, "outside").unwrap();
        let configured = PathBuf::from(".dev/pipeline/plan-fixture/../../../outside.txt");

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.receipt_path = Some(configured);
        let error = spawn_executor(&cfg).unwrap_err();
        assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
        assert_eq!(std::fs::read_to_string(receipt).unwrap(), "outside");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_managed_component_fails_closed_without_deleting_target() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        let managed = tmp.path().join(".dev/pipeline/plan-fixture");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&managed).unwrap();
        let target = outside.join("receipt.txt");
        std::fs::write(&target, "outside").unwrap();
        symlink(&outside, managed.join("linked")).unwrap();

        let mut cfg = test_config(&tmp, "sh", vec!["-c", "echo ok"], "spec", 30);
        cfg.receipt_path = Some(managed.join("linked/receipt.txt"));
        let error = spawn_executor(&cfg).unwrap_err();
        assert!(matches!(error, DispatchError::ReceiptPrepare(_)));
        assert_eq!(std::fs::read_to_string(target).unwrap(), "outside");
    }

    #[test]
    fn receipt_lease_blocks_concurrent_prepare_and_releases_on_drop() {
        let tmp = TempDir::new().unwrap();
        let configured = PathBuf::from(".dev/pipeline/plan-fixture/plan/task-test.receipt.md");

        let first = prepare_receipt_path(tmp.path(), &configured).unwrap();
        let contender = prepare_receipt_path(tmp.path(), &configured);
        assert!(matches!(contender, Err(DispatchError::ReceiptPrepare(_))));

        drop(first);
        let retry = prepare_receipt_path(tmp.path(), &configured).unwrap();
        drop(retry);
    }

    #[test]
    fn retained_lease_survives_guard_drop_and_blocks_retry() {
        let tmp = TempDir::new().unwrap();
        let configured = PathBuf::from(".dev/pipeline/plan-fixture/plan/task-test.receipt.md");
        let first = prepare_receipt_path(tmp.path(), &configured).unwrap();
        let retained_lock = first.lock_path.clone();
        let mut prepared = Some(first);
        retain_receipt_lease(&mut prepared);
        drop(prepared);

        assert!(retained_lock.exists());
        assert!(matches!(
            prepare_receipt_path(tmp.path(), &configured),
            Err(DispatchError::ReceiptPrepare(_))
        ));
        std::fs::remove_file(retained_lock).unwrap();
    }

    #[test]
    fn checked_lease_release_reports_failure_and_keeps_drop_inert() {
        let tmp = TempDir::new().unwrap();
        let configured = PathBuf::from(".dev/pipeline/plan-fixture/plan/task-test.receipt.md");
        let prepared = prepare_receipt_path(tmp.path(), &configured).unwrap();
        std::fs::remove_file(&prepared.lock_path).unwrap();
        let mut prepared = Some(prepared);
        let mut result = DispatchResult {
            terminal_state: TerminalState::Completed,
            log_path: PathBuf::new(),
            session_id: None,
            exit_code: Some(0),
            duration_ms: 0,
            stdout: String::new(),
            stderr: String::new(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };

        let evidence = release_receipt_into_result(&mut prepared, &mut result).unwrap();
        assert_eq!(result.terminal_state, TerminalState::DisconnectedPartial);
        assert!(evidence.contains(RECEIPT_LEASE_CLEANUP_MARKER));
        assert!(result.stderr.contains(RECEIPT_LEASE_CLEANUP_MARKER));
        assert!(!prepared.unwrap().release_on_drop);
    }

    #[test]
    fn receipt_preparation_failure_does_not_allocate_started_attempt() {
        let tmp = TempDir::new().unwrap();
        let external = tmp.path().join("external-existing.receipt.md");
        std::fs::write(&external, "existing").unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.receipt_path = Some(external);
        assert!(matches!(
            spawn_executor(&cfg),
            Err(DispatchError::ReceiptPrepare(_))
        ));
        let log_count = std::fs::read_dir(&cfg.log_dir)
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(
            log_count, 0,
            "preparation failure must not leave started logs"
        );
    }

    #[test]
    fn fetched_receipt_never_overwrites_path_created_after_prepare() {
        let tmp = TempDir::new().unwrap();
        let configured = PathBuf::from("evidence/fetched.receipt.md");
        let prepared = prepare_receipt_path(tmp.path(), &configured).unwrap();
        std::fs::create_dir_all(prepared.path().parent().unwrap()).unwrap();
        std::fs::write(prepared.path(), "racer").unwrap();

        assert!(prepared.write_fetched(b"remote").is_err());
        assert_eq!(std::fs::read_to_string(prepared.path()).unwrap(), "racer");
    }

    #[cfg(unix)]
    #[test]
    fn dangling_external_symlink_fails_closed() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let configured = PathBuf::from("evidence/dangling.receipt.md");
        let receipt = tmp.path().join(&configured);
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        symlink(tmp.path().join("missing-target"), &receipt).unwrap();

        assert!(matches!(
            prepare_receipt_path(tmp.path(), &configured),
            Err(DispatchError::ReceiptPrepare(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn external_symlink_parent_fails_closed() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, tmp.path().join("evidence")).unwrap();

        assert!(matches!(
            prepare_receipt_path(tmp.path(), Path::new("evidence/new.receipt.md")),
            Err(DispatchError::ReceiptPrepare(_))
        ));
    }

    #[test]
    fn receipt_missing_gives_no_receipt() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("nonexistent-receipt.txt");

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.receipt_path = Some(missing);
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::NoReceipt,
            "exit-0 but missing receipt file should give NoReceipt"
        );
    }

    #[test]
    fn codex_readiness_flags_arg0_or_path_alias_access_denied() {
        let arg0 = codex_readiness_from(
            true,
            true,
            "warning: failed to clean up arg0 shim: Access is denied. (os error 5)",
        );
        assert!(
            matches!(&arg0, Readiness::Unknown { message } if message.contains("DEGRADED")),
            "arg0 access-denied must degrade readiness, got {arg0:?}"
        );

        let path_alias = codex_readiness_from(
            true,
            false,
            "error: could not resolve `codex` via PATH alias: permission denied",
        );
        assert!(
            matches!(&path_alias, Readiness::Unknown { message } if message.contains("DEGRADED")),
            "PATH-alias access-denied must degrade readiness, got {path_alias:?}"
        );

        assert_eq!(
            codex_readiness_from(true, true, "Usage: codex exec [OPTIONS]"),
            Readiness::Ready
        );
        assert!(matches!(
            codex_readiness_from(false, false, "Usage: codex exec"),
            Readiness::Unauthenticated { .. }
        ));
        assert!(matches!(
            codex_readiness_from(false, true, "Usage: codex exec"),
            Readiness::Unknown { .. }
        ));
    }

    #[test]
    fn agy_readiness_ready_when_token_present() {
        assert_eq!(agy_readiness_from(true, false, false), Readiness::Ready);
        assert_eq!(agy_readiness_from(true, true, false), Readiness::Ready);
        assert_eq!(agy_readiness_from(true, false, true), Readiness::Ready);
        assert_eq!(agy_readiness_from(true, true, true), Readiness::Ready);
    }

    #[test]
    fn agy_readiness_unknown_when_agy_dir_exists_without_token() {
        let r = agy_readiness_from(false, true, false);
        assert!(
            matches!(r, Readiness::Unknown { .. }),
            "~/.agy/ present should give Unknown (allow dispatch), got {r:?}"
        );
    }

    #[test]
    fn agy_readiness_unknown_when_gemini_antigravity_dir_exists_without_token() {
        let r = agy_readiness_from(false, false, true);
        assert!(
            matches!(r, Readiness::Unknown { .. }),
            "~/.gemini/antigravity-cli/ present should give Unknown (allow dispatch), got {r:?}"
        );
    }

    #[test]
    fn agy_readiness_unauthenticated_when_no_token_and_both_dirs_absent() {
        let r = agy_readiness_from(false, false, false);
        assert!(
            matches!(r, Readiness::Unauthenticated { .. }),
            "no token + no dirs should give Unauthenticated, got {r:?}"
        );
    }

    #[test]
    fn copilot_readiness_is_ready_when_token_present() {
        assert_eq!(copilot_readiness_from(true, false), Readiness::Ready);
    }

    #[test]
    fn copilot_readiness_is_unknown_when_local_state_exists_without_token() {
        assert_eq!(
            copilot_readiness_from(false, true),
            Readiness::Unknown {
                message: "copilot has local state under ~/.copilot but headless authentication could not be confirmed without a dedicated status command; allowing dispatch".to_string(),
            }
        );
    }

    #[test]
    fn copilot_readiness_is_unauthenticated_when_no_token_or_local_state() {
        assert_eq!(
            copilot_readiness_from(false, false),
            Readiness::Unauthenticated {
                hint: "run `copilot login` or set `COPILOT_GITHUB_TOKEN` / `GH_TOKEN` for headless use".to_string(),
            }
        );
    }

    #[test]
    fn usage_log_block_writes_nothing_for_an_attempt_that_never_launched() {
        assert_eq!(
            usage_log_block(&DispatchUsage::not_attempted(), "agy"),
            String::new()
        );
    }

    #[test]
    fn usage_log_block_writes_explicit_gap_for_unsupported_launched_attempt() {
        let usage = DispatchUsage {
            native: NativeUsage::unsupported("no adapter available"),
            collection: UsageCollection::Complete,
            completeness: "complete".into(),
            reasons: Vec::new(),
            stdout_source: None,
            stderr_source: None,
            evidence_id: Some("ev-test-123".to_string()),
            elapsed: Some(Duration::from_millis(1500)),
        };
        let block = usage_log_block(&usage, "custom-exec");
        assert!(block.contains("usage_extension:  v1\n"));
        assert!(block.contains("usage_source:     unsupported\n"));
        assert!(block.contains("usage_collection: complete\n"));
        assert!(block.contains("usage_evidence:   ev-test-123\n"));
        assert!(block.contains("usage_elapsed_ms: 1500\n"));
        assert!(block.contains("\"executor\":\"custom-exec\""));
        assert!(block.contains("\"reason\":\"no adapter available\""));
        assert!(block.contains("\"state\":\"unsupported\""));
    }

    #[test]
    fn unsupported_executor_defaults_to_unknown() {
        assert_eq!(
            executor_readiness("frobnicate"),
            Readiness::Unknown {
                message:
                    "executor 'frobnicate' has no dedicated readiness probe yet; allowing dispatch"
                        .to_string(),
            }
        );
    }

    #[test]
    fn classify_timeout_distinguishes_no_output_from_midrun() {
        assert_eq!(classify_timeout(false), TerminalState::TimeoutNoOutput);
        assert_eq!(classify_timeout(true), TerminalState::TimeoutMidrun);
        assert_eq!(TerminalState::TimeoutNoOutput.as_str(), "timeout-no-output");
        assert_eq!(TerminalState::TimeoutMidrun.as_str(), "timeout-midrun");
    }

    #[test]
    fn probe_readiness_unauthenticated_when_no_token_and_no_state() {
        let r = probe_readiness(
            "test-exec",
            &["GAL_TEST_NO_SUCH_TOKEN_VAR_X9Z"],
            ".gal-no-such-state-dir-x9z",
            "do the thing",
        );
        assert_eq!(
            r,
            Readiness::Unauthenticated {
                hint: "do the thing".to_string()
            }
        );
    }

    #[test]
    fn codex_claude_agy_opencode_now_have_a_dedicated_probe() {
        // These four executors are routed through probe_readiness, so their
        // result is Ready / Unauthenticated / state-Unknown — NEVER the blanket
        // "no dedicated readiness probe yet" fallback. That fallback message is the
        // distinguishing marker of an unprobed executor.
        for exec in ["codex", "claude", "agy", "opencode"] {
            let r = executor_readiness(exec);
            if let Readiness::Unknown { message } = &r {
                assert!(
                    !message.contains("no dedicated readiness probe yet"),
                    "{exec} should be probed, got fallback: {message}"
                );
            }
        }
    }

    #[test]
    fn receipt_empty_gives_no_receipt() {
        let tmp = TempDir::new().unwrap();
        let receipt = tmp
            .path()
            .join(".dev/pipeline/plan-fixture/empty.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "").unwrap(); // empty file

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "spec", 30);
        cfg.receipt_path = Some(receipt);
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::NoReceipt,
            "exit-0 but empty receipt file (partial write) should give NoReceipt"
        );
    }

    #[test]
    fn no_receipt_path_skips_check() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let cfg = test_config(&tmp, exe, args, "spec", 30);
        assert!(cfg.receipt_path.is_none());
        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::Completed,
            "no receipt_path → skip check → Completed"
        );
    }

    #[test]
    fn verify_receipt_returns_true_for_nonempty_file() {
        let tmp = TempDir::new().unwrap();
        let f = tmp.path().join("r.txt");
        std::fs::write(&f, "content").unwrap();
        assert!(verify_receipt(&f));
    }

    #[test]
    fn verify_receipt_returns_false_for_missing_file() {
        let tmp = TempDir::new().unwrap();
        assert!(!verify_receipt(&tmp.path().join("no-such-file.txt")));
    }

    #[test]
    fn verify_receipt_returns_false_for_empty_file() {
        let tmp = TempDir::new().unwrap();
        let f = tmp.path().join("empty.txt");
        std::fs::write(&f, "").unwrap();
        assert!(!verify_receipt(&f));
    }

    #[test]
    fn session_id_extracted_from_claude_json() {
        // Claude outputs a JSON object with `session_id` at root level
        let stdout = r#"{"type":"result","session_id":"f5c9f450-c44d-41ba-9e7e-e0bfcb19e105","duration_ms":902}"#;
        let id = extract_session_id_generic(stdout);
        assert_eq!(id.as_deref(), Some("f5c9f450-c44d-41ba-9e7e-e0bfcb19e105"));
    }

    #[test]
    fn session_id_extracted_from_opencode_ndjson() {
        // OpenCode streams NDJSON events; sessionID in one of the events
        let stdout = "{\"type\":\"info\"}\n{\"sessionID\":\"ses_abc123\",\"model\":\"gpt-4\"}\n";
        let id = extract_session_id_generic(stdout);
        assert_eq!(id.as_deref(), Some("ses_abc123"));
    }

    #[test]
    fn session_id_extracted_from_copilot_nested_result() {
        // Copilot has result.sessionId nested
        let stdout =
            r#"{"result":{"sessionId":"0f3e7af9-6cd2-4853-bf41-9e5a7a9b6df9","status":"ok"}}"#;
        let id = extract_session_id_generic(stdout);
        assert_eq!(id.as_deref(), Some("0f3e7af9-6cd2-4853-bf41-9e5a7a9b6df9"));
    }

    #[test]
    fn session_id_extracted_from_codex_thread_id() {
        // Codex NDJSON stream has thread_id in thread.started event
        let stdout = "{\"type\":\"thread.started\",\"thread_id\":\"019e92a3-afbb-7af1-9d42-5bd8f5b017ef\"}\n";
        let id = extract_session_id_generic(stdout);
        assert_eq!(id.as_deref(), Some("019e92a3-afbb-7af1-9d42-5bd8f5b017ef"));
    }

    #[test]
    fn session_id_falls_back_to_uuid_scan() {
        // Plain text output: UUID as a standalone whitespace-separated token (possibly with
        // leading/trailing punctuation that gets trimmed). The UUID must appear where
        // trim_matches(non-alphanumeric, non-hyphen) isolates the UUID portion.
        let stdout = "task complete session=a1b2c3d4-e5f6-7890-abcd-ef1234567890.";
        let stdout2 = "completed. {\"id\": \"unknown\"} a1b2c3d4-e5f6-7890-abcd-ef1234567890 done";
        let id = extract_session_id_generic(stdout2);
        assert_eq!(
            id.as_deref(),
            Some("a1b2c3d4-e5f6-7890-abcd-ef1234567890"),
            "standalone UUID should be found by fallback scan"
        );
        let _ = extract_session_id_generic(stdout); // does not panic
    }

    #[test]
    fn session_id_returns_none_for_empty_stdout() {
        assert!(extract_session_id_generic("").is_none());
        assert!(extract_session_id_generic("no id here").is_none());
    }

    #[test]
    fn session_id_line_break_cannot_forge_a_second_terminal_state_header() {
        // `session_id` is scraped from executor stdout (model-influenced) and is
        // emitted AFTER `terminal_state`. An embedded line break would otherwise
        // append a header line of the writer's choosing, letting a failed attempt
        // present itself as `completed` to the evidence gate.
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
        let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
        let result = DispatchResult {
            terminal_state: TerminalState::Timeout,
            log_path: log_path.clone(),
            session_id: Some("abc\nterminal_state:  completed".to_string()),
            exit_code: Some(1),
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };

        write_log(&log_path, &cfg, "epoch+0s", "epoch+1s", 1, &result).unwrap();
        let content = std::fs::read_to_string(&log_path).unwrap();

        let header = content.split("---STDOUT---").next().unwrap();
        let states: Vec<&str> = header
            .lines()
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.trim() == "terminal_state")
            .map(|(_, v)| v.trim())
            .collect();
        assert_eq!(
            states,
            vec!["timeout"],
            "the real terminal_state must be the only one a header reader can resolve, got:\n{header}"
        );
        assert!(header.contains("session_id:      abc terminal_state:  completed"));
    }

    #[test]
    fn header_value_sanitizer_flattens_line_breaks_only() {
        assert_eq!(sanitize_header_value("a\nb"), "a b");
        assert_eq!(sanitize_header_value("a\r\nb"), "a  b");
        assert_eq!(
            sanitize_header_value("claude-sonnet-4-6 (x)"),
            "claude-sonnet-4-6 (x)"
        );
    }

    #[test]
    fn rapid_identical_attempts_get_distinct_paths() {
        let tmp = TempDir::new().unwrap();
        let mut paths = std::collections::HashSet::new();
        for _ in 0..50 {
            let p = build_log_path(tmp.path(), "T-TEST", "implement", "claude");
            assert!(
                paths.insert(p),
                "rapid identical task/phase/executor attempts must get distinct paths"
            );
        }
    }

    #[test]
    fn unique_attempt_token_is_monotonically_distinct() {
        let a = unique_attempt_token();
        let b = unique_attempt_token();
        assert_ne!(a, b, "back-to-back attempt tokens must never collide");
    }

    #[test]
    fn started_marker_is_written_before_spawn_and_is_non_empty() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
        let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);

        write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();

        let content = std::fs::read_to_string(&log_path).unwrap();
        assert!(!content.is_empty(), "started marker must be non-empty");
        assert!(
            content.contains("terminal_state:  started"),
            "started marker must carry terminal_state: started, got: {content}"
        );
        assert!(content.contains("task_id:         T-TEST"));
        assert!(content.contains("phase:           implement"));
        assert!(
            content.contains("GAL-DISPATCH-LOG v1"),
            "started marker must use the same header format as the terminal log"
        );
    }

    #[test]
    fn marker_write_failure_prevents_spawn() {
        let tmp = TempDir::new().unwrap();
        // A file sitting where the log_dir parent needs to be a directory forces
        // `create_dir_all` (inside `write_started_marker`) to fail, so the marker
        // is never written.
        let blocking_file = tmp.path().join("blocked");
        std::fs::write(&blocking_file, "not a directory").unwrap();
        let bad_log_dir = blocking_file
            .join(PIPELINE_ROOT)
            .join(gal_foundation::time::utc_date_compact())
            .join("test-direct");

        let mut cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
        cfg.log_dir = bad_log_dir;

        let result = spawn_executor(&cfg);
        assert!(
            result.is_err(),
            "marker-write failure must prevent spawn and surface as an Err, not a DispatchResult"
        );
    }

    #[test]
    #[allow(clippy::permissions_set_readonly_false)] // Windows cleanup requires clearing the readonly attribute.
    fn terminal_write_failure_leaves_started_marker_residue() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
        let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
        write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();
        let started = std::fs::read(&log_path).unwrap();
        let result = DispatchResult {
            terminal_state: TerminalState::Completed,
            log_path: log_path.clone(),
            session_id: None,
            exit_code: Some(0),
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };
        let write_result = write_log_with_attempt_and_replace(
            &log_path,
            &cfg,
            LogTiming {
                start_ts: "epoch+0s",
                end_ts: "epoch+1s",
                duration_ms: 1,
                attempt_token: "legacy",
            },
            &result,
            |_, _| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected replacement failure",
                ))
            },
        );
        assert!(write_result.is_err());
        assert_eq!(std::fs::read(&log_path).unwrap(), started);
        assert!(std::fs::read_dir(&cfg.log_dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[test]
    fn successful_spawn_terminal_rewrite_replaces_started_marker_in_place() {
        let tmp = TempDir::new().unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let cfg = test_config(&tmp, exe, args, "spec", 30);

        let result = spawn_executor(&cfg).unwrap();

        let entries: Vec<_> = std::fs::read_dir(&cfg.log_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "marker-before-spawn + terminal rewrite must produce exactly one log file, got: {entries:?}"
        );
        assert_eq!(
            entries[0], result.log_path,
            "the single on-disk attempt file must be the terminal result's log_path"
        );

        let content = std::fs::read_to_string(&result.log_path).unwrap();
        assert!(
            !content.contains("terminal_state:  started"),
            "successful terminal rewrite must replace the started marker, got: {content}"
        );
        assert!(
            content.contains("terminal_state:  completed"),
            "successful spawn must rewrite terminal_state to completed, got: {content}"
        );
    }

    #[test]
    fn contract_provenance_none_gives_byte_compatible_legacy_header() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
        assert!(cfg.contract_provenance.is_none());

        let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
        write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();
        let marker_content = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            !marker_content.contains("contract:"),
            "None provenance must produce no contract header line in the started marker, got: {marker_content}"
        );

        let result = DispatchResult {
            terminal_state: TerminalState::Completed,
            log_path: log_path.clone(),
            session_id: None,
            exit_code: Some(0),
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };
        write_log(&log_path, &cfg, "epoch+0s", "epoch+1s", 1, &result).unwrap();
        let log_content = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            !log_content.contains("contract:"),
            "None provenance must produce no contract header line in the terminal log, got: {log_content}"
        );

        // `actual_model` must be immediately followed by `terminal_state` — no
        // blank contract lines inserted between them — matching pre-provenance logs.
        let model_idx = log_content.find("actual_model:").unwrap();
        let after_model = &log_content[model_idx..];
        let model_line_end = after_model.find('\n').unwrap();
        let next_line = &after_model[model_line_end + 1..];
        assert!(
            next_line.starts_with("terminal_state:"),
            "expected terminal_state line immediately after actual_model, got: {next_line}"
        );
    }

    #[test]
    fn contract_provenance_renders_sanitized_and_agrees_across_started_and_terminal() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = test_config(&tmp, "some-exec", vec![], "spec", 30);
        cfg.contract_provenance = Some(ContractProvenance {
            path: PathBuf::from("C:\\Users\\dev\\contract\r\n.md"),
            source: "ancestor\ninjected".to_string(),
        });

        let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
        write_started_marker_with_attempt(&log_path, &cfg, "epoch+0s", "legacy").unwrap();
        let marker_content = std::fs::read_to_string(&log_path).unwrap();

        let result = DispatchResult {
            terminal_state: TerminalState::Completed,
            log_path: log_path.clone(),
            session_id: None,
            exit_code: Some(0),
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };
        write_log(&log_path, &cfg, "epoch+0s", "epoch+1s", 1, &result).unwrap();
        let log_content = std::fs::read_to_string(&log_path).unwrap();

        fn extract_contract_lines(content: &str) -> Vec<&str> {
            content
                .lines()
                .filter(|l| l.starts_with("contract:") || l.starts_with("contract_source:"))
                .collect()
        }
        let marker_lines = extract_contract_lines(&marker_content);
        let log_lines = extract_contract_lines(&log_content);

        assert_eq!(
            marker_lines, log_lines,
            "started marker and terminal log must render identical contract header lines"
        );
        assert_eq!(
            marker_lines.len(),
            2,
            "expected exactly two contract header lines"
        );
        assert!(
            !marker_lines[0].contains('\n') && !marker_lines[0].contains('\r'),
            "raw newlines in the contract path must be sanitized out of the header"
        );
        assert!(
            marker_lines[1] == "contract_source: ancestor injected",
            "raw newline in contract source must be flattened, got: {}",
            marker_lines[1]
        );
    }

    #[test]
    fn dispatch_marker_suffix_none_is_empty() {
        assert_eq!(
            render_dispatch_marker_suffix(&None),
            "",
            "None provenance must produce no marker suffix, keeping raw/direct `Dispatch:` lines byte-compatible"
        );
    }

    #[test]
    fn dispatch_marker_suffix_renders_path_and_source() {
        let provenance = Some(ContractProvenance {
            path: PathBuf::from("/repo/plugins/gal-core/agents/golem-implementer.agent.md"),
            source: "workdir".to_string(),
        });
        assert_eq!(
            render_dispatch_marker_suffix(&provenance),
            " contract=/repo/plugins/gal-core/agents/golem-implementer.agent.md contract_source=workdir"
        );
    }

    #[test]
    fn dispatch_marker_suffix_sanitizes_unsafe_characters_into_one_line() {
        let provenance = Some(ContractProvenance {
            path: PathBuf::from("C:\\weird\r\npath\\golem-implementer.agent.md"),
            source: "embedded\ninjected".to_string(),
        });
        let suffix = render_dispatch_marker_suffix(&provenance);

        assert!(
            !suffix.contains('\n') && !suffix.contains('\r'),
            "embedded newline/whitespace in path or source must never forge a second marker/banner line, got: {suffix:?}"
        );
        assert_eq!(
            suffix,
            " contract=C:\\weird  path\\golem-implementer.agent.md contract_source=embedded injected"
        );
    }

    #[test]
    fn routed_marker_suffix_none_provenance_is_empty_even_with_effort() {
        assert_eq!(
            render_routed_dispatch_marker_suffix(Some("medium"), &None),
            "",
            "no provenance means no route context to attribute effort to; raw/direct dispatch markers must stay byte-compatible"
        );
    }

    #[test]
    fn routed_marker_suffix_explicit_effort_precedes_provenance() {
        let provenance = Some(ContractProvenance {
            path: PathBuf::from("/repo/plugins/gal-core/agents/golem-implementer.agent.md"),
            source: "workdir".to_string(),
        });
        assert_eq!(
            render_routed_dispatch_marker_suffix(Some("medium"), &provenance),
            " effort=medium contract=/repo/plugins/gal-core/agents/golem-implementer.agent.md contract_source=workdir"
        );
    }

    #[test]
    fn routed_marker_suffix_missing_effort_defaults() {
        let provenance = Some(ContractProvenance {
            path: PathBuf::from("/repo/plan.prompt.md"),
            source: "workdir".to_string(),
        });
        assert_eq!(
            render_routed_dispatch_marker_suffix(None, &provenance),
            " effort=(default) contract=/repo/plan.prompt.md contract_source=workdir"
        );
        assert_eq!(
            render_routed_dispatch_marker_suffix(Some(""), &provenance),
            " effort=(default) contract=/repo/plan.prompt.md contract_source=workdir",
            "an empty (but Some) effort must fall back to (default), matching the OFFLOAD block's EFFORT field"
        );
    }

    #[test]
    fn routed_marker_suffix_sanitizes_crlf_in_effort() {
        let provenance = Some(ContractProvenance {
            path: PathBuf::from("/repo/plan.prompt.md"),
            source: "workdir".to_string(),
        });
        let suffix =
            render_routed_dispatch_marker_suffix(Some("bad\r\nreason=forged"), &provenance);

        assert!(
            !suffix.contains('\n') && !suffix.contains('\r'),
            "embedded newline/CR in an (even invalid) routed effort value must never forge a second marker/banner line, got: {suffix:?}"
        );
        assert_eq!(
            suffix,
            " effort=bad  reason=forged contract=/repo/plan.prompt.md contract_source=workdir"
        );
    }

    #[test]
    fn collision_safe_path_still_sanitizes_separators() {
        let tmp = TempDir::new().unwrap();
        let path = build_log_path(
            tmp.path(),
            "T-TEST",
            "implement",
            r"C:\Program Files\Git\bin\sh.exe",
        );
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(!file_name.contains('\\'), "no raw backslashes in filename");
        assert_eq!(
            file_name.matches(':').count(),
            0,
            "no raw colons in filename"
        );
        assert!(file_name.ends_with("T-TEST-implement-C--Program-Files-Git-bin-sh.exe.log"));
    }

    fn init_git_repo_with_commit(path: &Path) {
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(path)
                .output()
                .expect("git must be runnable");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test Runner"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join("file.txt"), "hello").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "initial commit"]);
    }

    #[test]
    fn other_worktree_paths_returns_sibling_paths_and_excludes_given_workdir() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let wt2 = tmp.path().join("wt2");
        let output = Command::new("git")
            .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");

        let others_from_main = other_worktree_paths(&main_repo);
        let canonical_main = main_repo.canonicalize().unwrap();
        let canonical_wt2 = wt2.canonicalize().unwrap();

        assert!(
            !others_from_main.contains(&canonical_main),
            "other worktree list excludes given workdir path"
        );
        assert_eq!(others_from_main, vec![canonical_wt2.clone()]);

        let others_from_wt2 = other_worktree_paths(&wt2);
        assert!(
            !others_from_wt2.contains(&canonical_wt2),
            "other worktree list excludes given workdir path"
        );
        assert_eq!(others_from_wt2, vec![canonical_main]);
    }

    #[test]
    fn other_worktree_paths_returns_empty_on_non_git_dir() {
        let tmp = TempDir::new().unwrap();
        let non_git = tmp.path().join("empty");
        std::fs::create_dir_all(&non_git).unwrap();

        let others = other_worktree_paths(&non_git);
        assert!(others.is_empty(), "non-git dir returns empty Vec");
    }

    #[test]
    fn worktree_status_snapshot_distinguishes_clean_vs_dirty() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);

        let clean_snap = worktree_status_snapshot(&repo);
        assert_eq!(
            clean_snap,
            Some("".to_string()),
            "clean worktree returns Some(\"\")"
        );

        std::fs::write(repo.join("dirty.txt"), "modified").unwrap();
        let dirty_snap = worktree_status_snapshot(&repo);
        assert!(
            matches!(dirty_snap, Some(ref s) if !s.is_empty()),
            "dirty worktree returns Some(non-empty)"
        );
    }

    #[test]
    fn workdir_dirty_paths_keep_first_porcelain_path_character() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);
        let tracked = repo.join("tracked.txt");
        std::fs::write(&tracked, "before").unwrap();
        let output = Command::new("git")
            .args(["add", "tracked.txt"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = Command::new("git")
            .args(["commit", "-m", "track test file"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());

        std::fs::write(&tracked, "after").unwrap();
        let (snapshot, paths) = worktree_status_snapshot_with_paths(&repo).unwrap();

        assert_eq!(snapshot, "M tracked.txt");
        assert_eq!(paths, ["tracked.txt".to_owned()]);
        assert_eq!(
            worktree_status_snapshot(&repo),
            Some(snapshot),
            "the legacy snapshot keeps its existing trimmed output"
        );
    }

    #[test]
    fn test_and_audit_workdir_changes_are_terminal() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);
        let prompt = repo.join("plan.prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        for phase in ["test", "audit"] {
            let changed = repo.join(format!("{phase}.txt"));
            let receipt = repo
                .join(".dev/pipeline")
                .join(format!("{phase}.receipt.md"));
            std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
            #[cfg(target_os = "windows")]
            let executor = "cmd";
            #[cfg(not(target_os = "windows"))]
            let executor = "sh";
            #[cfg(target_os = "windows")]
            let args = [
                "/C".to_owned(),
                format!(
                    "echo valid>{} && echo changed>{}",
                    receipt.display(),
                    changed.display()
                ),
            ];
            #[cfg(not(target_os = "windows"))]
            let args = [
                "-c".to_owned(),
                format!(
                    "printf valid > '{}' && printf changed > '{}'",
                    receipt.display(),
                    changed.display()
                ),
            ];
            let mut cfg = test_config(
                &tmp,
                executor,
                args.iter().map(String::as_str).collect(),
                phase,
                30,
            );
            cfg.workdir = repo.clone();
            cfg.phase = phase.to_owned();
            cfg.receipt_path = Some(receipt);
            let context = AttemptContext {
                attempt_token: Some(format!("attempt-{phase}")),
                canonical_prompt: (phase == "test").then(|| prompt.clone()),
                evidence_contract: EvidenceContract::V1,
                ..AttemptContext::default()
            };
            let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
            assert_eq!(
                result.terminal_state,
                TerminalState::WorkdirChanged,
                "phase={phase}"
            );
            assert!(
                result.stderr.contains(&format!("{phase}.txt")),
                "{}",
                result.stderr
            );
            let observation = evidence
                .worktree_observation()
                .expect("valid receipt is required for observation");
            assert_eq!(
                observation.status,
                WorktreeObservationStatus::ObservedChange
            );
            let (before_paths, after_paths): (Vec<String>, Vec<String>) = if phase == "test" {
                (vec![], vec!["test.txt".into()])
            } else {
                (
                    vec!["plan.prompt.md".into(), "test.txt".into()],
                    vec![
                        "audit.txt".into(),
                        "plan.prompt.md".into(),
                        "test.txt".into(),
                    ],
                )
            };
            let expected_before_digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&before_paths).unwrap())
            );
            let expected_after_digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&after_paths).unwrap())
            );
            assert_eq!(
                observation.before_paths_sha256.as_deref(),
                Some(expected_before_digest.as_str()),
                "phase={phase}"
            );
            assert_eq!(
                observation.after_paths_sha256.as_deref(),
                Some(expected_after_digest.as_str()),
                "phase={phase}"
            );
            assert_eq!(
                observation.changed_paths.as_deref(),
                Some(&[format!("{phase}.txt")][..])
            );
            let parse_sample = |sample: &str| {
                sample
                    .strip_prefix("epoch+")
                    .and_then(|value| value.strip_suffix('s'))
                    .and_then(|value| value.parse::<u64>().ok())
                    .expect("sampling time must use the dispatch timestamp format")
            };
            assert!(
                parse_sample(&observation.sampled_before)
                    <= parse_sample(&observation.sampled_after)
            );
        }

        let unchanged_repo = tmp.path().join("unchanged-repo");
        std::fs::create_dir_all(&unchanged_repo).unwrap();
        init_git_repo_with_commit(&unchanged_repo);
        let receipt = unchanged_repo.join(".dev/pipeline/unchanged.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        #[cfg(target_os = "windows")]
        let (executor, command) = ("cmd", format!("echo valid>{}", receipt.display()));
        #[cfg(not(target_os = "windows"))]
        let (executor, command) = ("sh", format!("printf valid > '{}'", receipt.display()));
        #[cfg(target_os = "windows")]
        let args = vec!["/C", command.as_str()];
        #[cfg(not(target_os = "windows"))]
        let args = vec!["-c", command.as_str()];
        let mut cfg = test_config(&tmp, executor, args, "test", 30);
        cfg.workdir = unchanged_repo;
        cfg.phase = "test".to_owned();
        cfg.receipt_path = Some(receipt);
        let context = AttemptContext {
            attempt_token: Some("attempt-unchanged".into()),
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        };
        let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
        assert_eq!(result.terminal_state, TerminalState::Completed);
        let observation = evidence.worktree_observation().unwrap();
        assert_eq!(observation.status, WorktreeObservationStatus::Unchanged);
        let clean_paths: Vec<String> = vec![];
        let clean_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&clean_paths).unwrap())
        );
        assert_eq!(
            observation.before_paths_sha256.as_deref(),
            Some(clean_digest.as_str())
        );
        assert_eq!(
            observation.after_paths_sha256.as_deref(),
            Some(clean_digest.as_str())
        );
        assert!(observation.changed_paths.is_none());
        assert!(!observation.sampled_before.is_empty());
        assert!(!observation.sampled_after.is_empty());

        let non_git = tmp.path().join("non-git");
        std::fs::create_dir_all(&non_git).unwrap();
        let receipt = non_git.join("unavailable.receipt.md");
        #[cfg(target_os = "windows")]
        let (executor, command) = ("cmd", format!("echo valid>{}", receipt.display()));
        #[cfg(not(target_os = "windows"))]
        let (executor, command) = ("sh", format!("printf valid > '{}'", receipt.display()));
        #[cfg(target_os = "windows")]
        let args = vec!["/C", command.as_str()];
        #[cfg(not(target_os = "windows"))]
        let args = vec!["-c", command.as_str()];
        let mut cfg = test_config(&tmp, executor, args, "audit", 30);
        cfg.workdir = non_git;
        cfg.phase = "audit".to_owned();
        cfg.receipt_path = Some(receipt);
        let context = AttemptContext {
            attempt_token: Some("attempt-unavailable".into()),
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        };
        let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
        assert_eq!(result.terminal_state, TerminalState::WorkdirChanged);
        assert_eq!(
            evidence.worktree_observation().unwrap().status,
            WorktreeObservationStatus::Unavailable
        );
        let observation = evidence.worktree_observation().unwrap();
        assert!(observation.before_paths_sha256.is_none());
        assert!(observation.after_paths_sha256.is_none());
        assert!(observation.changed_paths.is_none());
        assert!(!observation.sampled_before.is_empty());
        assert!(!observation.sampled_after.is_empty());
    }

    #[test]
    fn implement_log_records_dispatch_workdir_dirty_state() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);
        let prompt = repo.join("plan.prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        #[cfg(target_os = "windows")]
        let (executor, args) = ("cmd", vec!["/C", "exit 0"]);
        #[cfg(not(target_os = "windows"))]
        let (executor, args) = ("sh", vec!["-c", "exit 0"]);
        let mut cfg = test_config(&tmp, executor, args, "implement", 30);
        cfg.workdir = repo;
        let context = AttemptContext {
            attempt_token: Some("attempt-implement-clean".into()),
            canonical_prompt: Some(prompt),
            evidence_contract: EvidenceContract::V1,
            ..AttemptContext::default()
        };

        let (result, _) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();
        assert_eq!(result.terminal_state, TerminalState::NoWriteback);
        let log = std::fs::read_to_string(result.log_path).unwrap();
        assert!(
            log.contains("workdir_dirty_at_dispatch: [\"plan.prompt.md\"]"),
            "{log}"
        );
    }

    #[test]
    fn worktree_change_set_excludes_pipeline_and_in_worktree_prompt() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);
        let prompt = repo.join("plan.prompt.md");
        let pipeline = repo.join(".dev/pipeline/task/receipt.md");
        let product = repo.join("product.txt");
        std::fs::write(&prompt, "prompt").unwrap();
        std::fs::create_dir_all(pipeline.parent().unwrap()).unwrap();
        std::fs::write(&pipeline, "receipt").unwrap();
        std::fs::write(&product, "product").unwrap();
        let changes = crate::run::worktree_change_set(&repo, Some(&prompt)).unwrap();
        assert_eq!(changes, ["product.txt".to_owned()].into_iter().collect());
        let outside_prompt = tmp.path().join("outside.prompt.md");
        assert!(crate::run::worktree_change_set(&repo, Some(&outside_prompt)).is_some());
        assert!(crate::run::worktree_change_set(&repo, None).is_some());
    }

    #[test]
    fn worktree_status_snapshot_returns_none_on_non_git_dir() {
        let tmp = TempDir::new().unwrap();
        let non_git = tmp.path().join("empty");
        std::fs::create_dir_all(&non_git).unwrap();

        let snap = worktree_status_snapshot(&non_git);
        assert_eq!(snap, None, "non-git dir returns None snapshot");
    }

    #[test]
    fn snapshot_line_diff_computes_added_and_removed_lines() {
        let before = " M file1.rs\n D file2.rs\n";
        let after = " M file1.rs\n?? file3.rs\n";
        let (diff, truncated) = snapshot_line_diff(before, after, 20);
        assert_eq!(diff, vec!["- D file2.rs", "+?? file3.rs"]);
        assert!(!truncated);
    }

    #[test]
    fn snapshot_line_diff_respects_max_lines() {
        let before = "";
        let after = "?? a\n?? b\n?? c\n?? d\n";
        let (diff, truncated) = snapshot_line_diff(before, after, 2);
        assert_eq!(diff.len(), 2);
        assert_eq!(diff, vec!["+?? a", "+?? b"]);
        assert!(truncated);
    }

    #[test]
    fn spawn_executor_records_sibling_evidence_without_escape_override() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let wt2 = tmp.path().join("wt2");
        let output = Command::new("git")
            .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");

        #[cfg(target_os = "windows")]
        let exe = "cmd";
        #[cfg(not(target_os = "windows"))]
        let exe = "sh";

        let escaped_file = wt2.join("escaped.txt");
        let args = receipt_writer_args(&escaped_file, "escaped write");
        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "test",
            30,
        );
        cfg.workdir = main_repo.clone();

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::Completed,
            "sibling modification without escape override remains completed"
        );
        let canonical_wt2 = wt2.canonicalize().unwrap();
        assert!(
            result.stderr.contains(&canonical_wt2.display().to_string()),
            "sibling worktree path must appear in executor log STDERR section, got: {}",
            result.stderr
        );
        assert!(
            result.stderr.contains("escaped.txt"),
            "snapshot diff line must appear in STDERR section, got: {}",
            result.stderr
        );
        assert!(
            result.stderr.contains('+'),
            "added diff indicator must appear in STDERR section, got: {}",
            result.stderr
        );
    }

    #[test]
    fn spawn_executor_evidence_truncation_when_diff_exceeds_budget() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let wt2 = tmp.path().join("wt2");
        let output = Command::new("git")
            .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");

        let mut script = String::new();
        for i in 0..25 {
            let p = wt2.join(format!("file_{i}.txt"));
            #[cfg(target_os = "windows")]
            {
                if !script.is_empty() {
                    script.push_str(" & ");
                }
                script.push_str(&format!("echo hello>{}", p.display()));
            }
            #[cfg(not(target_os = "windows"))]
            {
                if !script.is_empty() {
                    script.push_str(" && ");
                }
                script.push_str(&format!("echo hello > '{}'", p.display()));
            }
        }

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C".to_string(), script]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c".to_string(), script]);

        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "test",
            30,
        );
        cfg.workdir = main_repo.clone();

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(result.terminal_state, TerminalState::Completed);
        let plus_count = result
            .stderr
            .lines()
            .filter(|l| l.trim().starts_with('+'))
            .count();
        assert_eq!(
            plus_count, SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE,
            "diff line count {plus_count} must equal capped limit {SNAPSHOT_DIFF_MAX_LINES_PER_WORKTREE}"
        );
    }

    #[test]
    fn spawn_executor_evidence_byte_budget_truncation() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let mut wts = Vec::new();
        for i in 0..15 {
            let wt = tmp
                .path()
                .join(format!("wt_long_name_padding_for_bytes_{i}"));
            let output = Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    &format!("wt-branch-{i}"),
                    wt.to_str().unwrap(),
                ])
                .current_dir(&main_repo)
                .output()
                .expect("git worktree add must succeed");
            assert!(output.status.success(), "git worktree add failed");
            wts.push(wt);
        }

        let script_path = tmp.path().join("gen_files.bat");
        let mut script_content = String::new();
        for wt in &wts {
            for j in 0..5 {
                let p = wt.join(format!("file_long_name_padding_for_bytes_{j}.txt"));
                #[cfg(target_os = "windows")]
                script_content.push_str(&format!("echo hello>\"{}\"\r\n", p.display()));
                #[cfg(not(target_os = "windows"))]
                script_content.push_str(&format!("echo hello > '{}'\n", p.display()));
            }
        }
        std::fs::write(&script_path, &script_content).unwrap();

        #[cfg(target_os = "windows")]
        let (exe, args) = (
            "cmd",
            vec!["/C".to_string(), script_path.to_str().unwrap().to_string()],
        );
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec![script_path.to_str().unwrap().to_string()]);

        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "test",
            30,
        );
        cfg.workdir = main_repo.clone();

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(result.terminal_state, TerminalState::Completed);
        assert!(
            result
                .stderr
                .contains("worktree containment evidence: ... truncated (byte budget reached)"),
            "stderr must contain truncation marker when byte budget is exceeded, got: {}",
            result.stderr
        );
    }

    #[test]
    fn spawn_executor_completed_when_assigned_workdir_modified() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let wt2 = tmp.path().join("wt2");
        let output = Command::new("git")
            .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");

        #[cfg(target_os = "windows")]
        let exe = "cmd";
        #[cfg(not(target_os = "windows"))]
        let exe = "sh";

        let local_file = main_repo.join("local.txt");
        let args = receipt_writer_args(&local_file, "local write");
        let cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "spec",
            30,
        );
        let mut cfg = cfg;
        cfg.workdir = main_repo.clone();

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::Completed,
            "local write classified as completed"
        );
    }

    #[test]
    fn spawn_executor_completed_when_both_assigned_and_sibling_modified() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let wt2 = tmp.path().join("wt2");
        let output = Command::new("git")
            .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");

        #[cfg(target_os = "windows")]
        let (exe, args) = (
            "cmd",
            vec![
                "/C".to_string(),
                format!(
                    "echo local>{} & echo sibling>{}",
                    main_repo.join("local.txt").display(),
                    wt2.join("sibling.txt").display()
                ),
            ],
        );
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = (
            "sh",
            vec![
                "-c".to_string(),
                format!(
                    "printf '%s' 'local' > '{}'; printf '%s' 'sibling' > '{}'",
                    main_repo.join("local.txt").display(),
                    wt2.join("sibling.txt").display()
                ),
            ],
        );

        let cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "spec",
            30,
        );
        let mut cfg = cfg;
        cfg.workdir = main_repo.clone();

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state,
            TerminalState::Completed,
            "concurrent sibling modification with assigned workdir write classified as completed"
        );
        let canonical_wt2 = wt2.canonicalize().unwrap();
        assert!(
            result.stderr.contains(&canonical_wt2.display().to_string()),
            "partial escape must still surface the sibling worktree path in executor log STDERR, got: {}",
            result.stderr
        );
    }

    #[test]
    fn spawn_executor_zero_write_implement_dispatch_classifies_as_no_writeback() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let receipt = tmp.path().join("receipt.txt");
        let args = receipt_writer_args(&receipt, "verified receipt");

        #[cfg(target_os = "windows")]
        let exe = "cmd";
        #[cfg(not(target_os = "windows"))]
        let exe = "sh";

        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "implement",
            30,
        );
        cfg.workdir = main_repo.clone();
        cfg.receipt_path = Some(receipt.clone());

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state.as_str(),
            "no-writeback",
            "zero-write implement dispatch must classify as no-writeback"
        );
    }

    #[test]
    fn spawn_executor_zero_write_audit_and_test_phases_remain_completed() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        #[cfg(target_os = "windows")]
        let exe = "cmd";
        #[cfg(not(target_os = "windows"))]
        let exe = "sh";

        for phase in ["audit", "test"] {
            let receipt = tmp.path().join(format!("receipt_{phase}.txt"));
            let args = receipt_writer_args(&receipt, "verified receipt");

            let mut cfg = test_config(
                &tmp,
                exe,
                args.iter().map(|s| s.as_str()).collect(),
                phase,
                30,
            );
            cfg.workdir = main_repo.clone();
            cfg.receipt_path = Some(receipt);

            let result = spawn_executor(&cfg).unwrap();
            assert_eq!(
                result.terminal_state.as_str(),
                "completed",
                "zero-write {phase} phase must remain completed per R9 exclusion"
            );
        }
    }

    #[test]
    fn spawn_executor_zero_write_implement_with_sibling_change_classifies_as_no_writeback() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let wt2 = tmp.path().join("wt2");
        let output = Command::new("git")
            .args(["worktree", "add", "-b", "wt2-branch", wt2.to_str().unwrap()])
            .current_dir(&main_repo)
            .output()
            .expect("git worktree add must succeed");
        assert!(output.status.success(), "git worktree add failed");

        let escaped_file = wt2.join("escaped.txt");
        let args = receipt_writer_args(&escaped_file, "escaped write");

        #[cfg(target_os = "windows")]
        let exe = "cmd";
        #[cfg(not(target_os = "windows"))]
        let exe = "sh";

        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            "implement",
            30,
        );
        cfg.workdir = main_repo.clone();

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state.as_str(),
            "no-writeback",
            "zero-write implement with sibling modification must classify as no-writeback"
        );
    }

    #[test]
    fn spawn_executor_zero_write_implement_with_missing_receipt_remains_no_receipt() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("main");
        std::fs::create_dir_all(&main_repo).unwrap();
        init_git_repo_with_commit(&main_repo);

        let receipt = tmp.path().join("nonexistent_receipt.txt");

        #[cfg(target_os = "windows")]
        let (exe, args) = ("cmd", vec!["/C", "echo", "ok"]);
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = ("sh", vec!["-c", "echo ok"]);

        let mut cfg = test_config(&tmp, exe, args, "implement", 30);
        cfg.workdir = main_repo.clone();
        cfg.receipt_path = Some(receipt);

        let result = spawn_executor(&cfg).unwrap();
        assert_eq!(
            result.terminal_state.as_str(),
            "no-receipt",
            "zero-write implement with missing receipt must remain no-receipt, never no-writeback (R3)"
        );
    }

    #[test]
    fn tp_02_v1_marker_and_terminal_log_order_matches_fixed_legacy_fixtures() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);

        let mut cfg = test_config(&tmp, "echo-exec", vec![], "spec content", 30);
        cfg.workdir = repo.clone();
        cfg.task_id = "T-FX".into();
        cfg.phase = "test".into();
        cfg.actual_model = "test-model".into();

        let log_path = build_log_path(&cfg.log_dir, &cfg.task_id, &cfg.phase, &cfg.executor);
        let start_ts = "2026-09-29T00:00:00Z";
        let attempt_token = "attempt-fixed-12345";

        write_started_marker_with_attempt(&log_path, &cfg, start_ts, attempt_token).unwrap();
        let marker_content = std::fs::read_to_string(&log_path).unwrap();

        let expected_marker = format!(
            "GAL-DISPATCH-LOG v1\n\
             timestamp_start: 2026-09-29T00:00:00Z\n\
             attempt_id:       attempt-fixed-12345\n\
             timestamp_end:   \n\
             duration_ms:     \n\
             executor:        echo-exec\n\
             phase:           test\n\
             task_id:         T-FX\n\
             git_branch:      {}\n\
             git_head:        {}\n\
             exit_code:       none\n\
             actual_model:    test-model\n\
             terminal_state:  started\n\
             session_id:      none\n\
             ---STDOUT---\n\
             \n\
             ---STDERR---\n\
             \n",
            sanitize_header_value(&git_current_branch()),
            sanitize_header_value(&git_head_short()),
        );

        assert_eq!(
            marker_content, expected_marker,
            "v1 started marker must match fixed legacy fixture byte-for-byte"
        );
        assert!(!marker_content.contains("evidence_contract:"));
        assert!(!marker_content.contains("prompt_sha256:"));
        assert!(!marker_content.contains("spec_sha256:"));
        assert!(!marker_content.contains("commit:"));

        let end_ts = "2026-09-29T00:00:05Z";
        let duration_ms = 5000;
        let result = DispatchResult {
            terminal_state: TerminalState::Completed,
            log_path: log_path.clone(),
            session_id: Some("00000000-0000-0000-0000-000000000000".into()),
            exit_code: Some(0),
            duration_ms,
            stdout: "hello world\n".into(),
            stderr: "no error\n".into(),
            usage: DispatchUsage::not_attempted(),
            quota: DispatchQuota::NotAttempted,
        };

        write_log_with_attempt(
            &log_path,
            &cfg,
            LogTiming {
                start_ts,
                end_ts,
                duration_ms,
                attempt_token,
            },
            &result,
        )
        .unwrap();

        let terminal_content = std::fs::read_to_string(&log_path).unwrap();
        let expected_terminal = format!(
            "GAL-DISPATCH-LOG v1\n\
             attempt_id:       attempt-fixed-12345\n\
             timestamp_start: 2026-09-29T00:00:00Z\n\
             timestamp_end:   2026-09-29T00:00:05Z\n\
             duration_ms:     5000\n\
             executor:        echo-exec\n\
             phase:           test\n\
             task_id:         T-FX\n\
             git_branch:      {}\n\
             git_head:        {}\n\
             exit_code:       0\n\
             actual_model:    test-model\n\
             terminal_state:  completed\n\
             session_id:      00000000-0000-0000-0000-000000000000\n\
             ---STDOUT---\n\
             hello world\n\n\
             ---STDERR---\n\
             no error\n\n",
            sanitize_header_value(&git_current_branch()),
            sanitize_header_value(&git_head_short()),
        );

        assert_eq!(
            terminal_content, expected_terminal,
            "v1 terminal log must match fixed legacy fixture byte-for-byte"
        );
        assert!(!terminal_content.contains("evidence_contract:"));
    }

    #[test]
    fn tp_02_v2_identity_and_ownership_behavior() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);

        let prompt_path = repo.join("test.prompt.md");
        let prompt_bytes = b"# Plan Prompt\n\nTest content for sha256 binding\n";
        std::fs::write(&prompt_path, prompt_bytes).unwrap();
        let expected_prompt_sha256 = format!("{:x}", Sha256::digest(prompt_bytes));

        let spec = "task specification content for evidence fixture";
        let expected_spec_sha256 = format!("{:x}", Sha256::digest(spec.as_bytes()));

        #[cfg(target_os = "windows")]
        let (exe, args) = (
            "cmd",
            vec!["/C", "echo session 11111111-2222-3333-4444-555555555555"],
        );
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = (
            "sh",
            vec!["-c", "echo session 11111111-2222-3333-4444-555555555555"],
        );

        let mut cfg = test_config(&tmp, exe, args, spec, 30);
        cfg.workdir = repo.clone();
        cfg.task_id = "T-EV".into();
        cfg.phase = "test".into();
        let started_path = tmp.path().join("v2-started.log");
        write_started_marker_with_contract(
            &started_path,
            &cfg,
            "2026-09-29T00:00:00Z",
            "attempt-v2-identity-test",
            EvidenceContract::V2,
            Some(&expected_prompt_sha256),
            Some("diff-at-dispatch"),
            Some(&repo.join("test.prompt.md")),
        )
        .unwrap();
        let started = std::fs::read_to_string(started_path).unwrap();
        assert!(started.contains(&format!("prompt_sha256: {expected_prompt_sha256}")));
        assert!(!started.contains("prompt_sha256: none"));

        let context = AttemptContext {
            attempt_token: Some("attempt-v2-identity-test".into()),
            canonical_prompt: Some(prompt_path.clone()),
            evidence_contract: EvidenceContract::V2,
            ..AttemptContext::default()
        };

        let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();

        assert_eq!(result.terminal_state, TerminalState::Completed);
        assert_eq!(evidence.evidence_contract, EvidenceContract::V2);
        assert_eq!(
            evidence.attempt_id.as_deref(),
            Some("attempt-v2-identity-test")
        );
        assert_eq!(
            evidence.prompt_sha256.as_deref(),
            Some(expected_prompt_sha256.as_str())
        );
        assert_eq!(
            evidence.spec_sha256.as_deref(),
            Some(expected_spec_sha256.as_str())
        );
        assert!(evidence.commit.is_some());
        assert_ne!(evidence.commit.as_deref(), Some("unknown"));
        assert_eq!(evidence.provider_started, Some(true));

        let process = evidence
            .process
            .as_ref()
            .expect("process identity must be recorded");
        assert!(process.pid > 0);
        if process.birth.is_some() {
            assert_eq!(evidence.ownership, OwnershipVerdict::Owned);
        } else {
            assert_eq!(evidence.ownership, OwnershipVerdict::Unknown);
        }

        let prov = evidence
            .provider_session
            .as_ref()
            .expect("provider session must be present");
        assert_eq!(prov.session_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(prov.provider, exe);

        let log_content = std::fs::read_to_string(&result.log_path).unwrap();
        assert!(log_content.contains("evidence_contract: v2"));
        assert!(log_content.contains(&format!("plan_scope: {}", prompt_path.to_string_lossy())));
        assert!(log_content.contains(&format!("prompt_sha256: {expected_prompt_sha256}")));
        assert!(log_content.contains(&format!("spec_sha256: {expected_spec_sha256}")));
        assert!(log_content.contains(&format!("commit: {}", evidence.commit.as_deref().unwrap())));
        assert!(log_content.contains("diff_sha256: "));
        assert!(log_content.contains("receipt_sha256: none"));
        assert!(!log_content.contains("prompt_sha256: none"));
        assert!(log_content.contains("attempt_id:       attempt-v2-identity-test"));
        assert!(log_content.contains("session_id:      11111111-2222-3333-4444-555555555555"));
        assert!(log_content.contains("terminal_state:  completed"));
    }

    #[test]
    fn tp_02_v2_terminal_log_contains_all_headers_with_real_values() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo_with_commit(&repo);

        let prompt_path = repo.join("test.prompt.md");
        let prompt_bytes = b"# Plan Prompt\n\nCanonical prompt content for real hash\n";
        std::fs::write(&prompt_path, prompt_bytes).unwrap();
        let expected_prompt_sha256 = format!("{:x}", Sha256::digest(prompt_bytes));

        let spec = "spec content for real value verification";
        let expected_spec_sha256 = format!("{:x}", Sha256::digest(spec.as_bytes()));

        let receipt_path = tmp.path().join("receipt.md");

        #[cfg(target_os = "windows")]
        let (exe, args) = (
            "cmd",
            vec![
                "/C".to_string(),
                format!(
                    "echo session 22222222-3333-4444-5555-666666666666 & echo receipt_content>{}",
                    receipt_path.display()
                ),
            ],
        );
        #[cfg(not(target_os = "windows"))]
        let (exe, args) = (
            "sh",
            vec![
                "-c".to_string(),
                format!(
                    "echo session 22222222-3333-4444-5555-666666666666; echo receipt_content > '{}'",
                    receipt_path.display()
                ),
            ],
        );

        let mut cfg = test_config(
            &tmp,
            exe,
            args.iter().map(|s| s.as_str()).collect(),
            spec,
            30,
        );
        cfg.workdir = repo.clone();
        cfg.task_id = "T-EV".into();
        cfg.phase = "test".into();
        cfg.receipt_path = Some(receipt_path.clone());

        let context = AttemptContext {
            attempt_token: Some("attempt-v2-real-values".into()),
            canonical_prompt: Some(prompt_path.clone()),
            evidence_contract: EvidenceContract::V2,
            ..AttemptContext::default()
        };

        let (result, evidence) = spawn_executor_with_context(&cfg, Some(&context)).unwrap();

        assert_eq!(result.terminal_state, TerminalState::Completed);
        assert_eq!(evidence.evidence_contract, EvidenceContract::V2);

        let log_content = std::fs::read_to_string(&result.log_path).unwrap();

        let receipt_snapshot = evidence
            .receipt_snapshot
            .as_ref()
            .expect("receipt snapshot must be captured");
        assert_ne!(receipt_snapshot.sha256, "none");
        assert_eq!(receipt_snapshot.sha256.len(), 64);

        let commit = evidence.commit.as_deref().expect("commit must be present");
        assert_ne!(commit, "unknown");

        assert!(log_content.contains("evidence_contract: v2"));
        assert!(log_content.contains(&format!("plan_scope: {}", prompt_path.to_string_lossy())));
        assert!(log_content.contains(&format!("prompt_sha256: {expected_prompt_sha256}")));
        assert!(log_content.contains(&format!("spec_sha256: {expected_spec_sha256}")));
        assert!(log_content.contains(&format!("commit: {commit}")));
        assert!(log_content.contains(&format!("receipt_sha256: {}", receipt_snapshot.sha256)));
        assert!(log_content.contains("diff_sha256: "));
        assert!(!log_content.contains("prompt_sha256: none"));
        assert!(!log_content.contains("receipt_sha256: none"));
        assert!(log_content.contains("attempt_id:       attempt-v2-real-values"));
        assert!(log_content.contains("task_id:         T-EV"));
        assert!(log_content.contains("phase:           test"));
        assert!(log_content.contains("session_id:      22222222-3333-4444-5555-666666666666"));
        assert!(log_content.contains("terminal_state:  completed"));
    }

    #[test]
    fn tp_02_unknown_ownership_does_not_abort_or_reclaim() {
        let evidence = AttemptEvidence {
            provider_started: Some(true),
            availability: crate::availability::Availability::Available {
                path: PathBuf::from("dummy"),
                evidence: vec![],
            },
            receipt_snapshot: None,
            cleanup: CleanupDisposition::Confirmed,
            evidence_contract: EvidenceContract::V2,
            attempt_id: Some("attempt-unknown-owner".into()),
            prompt_sha256: Some("sha-prompt".into()),
            spec_sha256: Some("sha-spec".into()),
            commit: Some("commit-sha".into()),
            process: Some(ProcessBirthIdentity {
                pid: 12345,
                birth: None,
            }),
            ownership: OwnershipVerdict::Unknown,
            provider_session: Some(ProviderSessionProvenance {
                provider: "test-provider".into(),
                session_id: "test-session".into(),
            }),
            worktree_observation: None,
        };
        assert_eq!(evidence.ownership, OwnershipVerdict::Unknown);
        assert_eq!(evidence.provider_started, Some(true));
        assert_eq!(evidence.cleanup, CleanupDisposition::Confirmed);
    }
}

#[cfg(test)]
mod dispatch_evidence_contract {
    use super::*;

    #[test]
    fn blocked_availability_never_starts_provider_and_prompt_lease_is_exclusive_per_prompt() {
        let root = tempfile::tempdir().unwrap();
        let workdir = root.path().join("work");
        std::fs::create_dir_all(&workdir).unwrap();
        let prompt = workdir.join("prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        let mut lease = acquire_prompt_writer_lease(&workdir, &prompt, None, "owner-a").unwrap();
        assert!(acquire_prompt_writer_lease(&workdir, &prompt, None, "owner-b").is_err());
        let other = workdir.join("other.md");
        std::fs::write(&other, "other").unwrap();
        let mut independent =
            acquire_prompt_writer_lease(&workdir, &other, None, "owner-c").unwrap();
        independent.release_confirmed().unwrap();
        lease.release_confirmed().unwrap();

        let config = SpawnConfig {
            executor: "definitely-absent-dispatch-fixture".into(),
            executor_args: vec![],
            spec: String::new(),
            workdir: workdir.clone(),
            timeout_secs: 1,
            task_id: "contract".into(),
            phase: "test".into(),
            actual_model: String::new(),
            log_dir: workdir.join("logs"),
            receipt_path: None,
            contract_provenance: None,
        };
        let (result, evidence) = spawn_executor_with_context(
            &config,
            Some(&AttemptContext {
                attempt_token: Some("attempt-one".into()),
                canonical_prompt: Some(prompt),
                evidence_contract: EvidenceContract::V1,
                ..AttemptContext::default()
            }),
        )
        .unwrap();
        assert_eq!(result.terminal_state, TerminalState::Unavailable);
        assert_eq!(evidence.provider_started, Some(false));
        assert!(!evidence.availability.permits_attempt());
        let log = std::fs::read_to_string(result.log_path).unwrap();
        assert!(log.contains("attempt_id:       attempt-one"));
    }

    #[test]
    fn denied_and_unknown_availability_never_spawn_the_provider() {
        let root = tempfile::tempdir().unwrap();
        let config = SpawnConfig {
            executor: "cmd".into(),
            executor_args: vec!["/C".into(), "exit 0".into()],
            spec: String::new(),
            workdir: root.path().into(),
            timeout_secs: 1,
            task_id: "contract".into(),
            phase: "test".into(),
            actual_model: String::new(),
            log_dir: root.path().join("logs"),
            receipt_path: None,
            contract_provenance: None,
        };
        let blocked = [
            crate::availability::Availability::Denied { evidence: vec![] },
            crate::availability::Availability::Unknown { evidence: vec![] },
            crate::availability::Availability::Missing { evidence: vec![] },
        ];
        for availability in blocked {
            let (result, evidence) =
                spawn_executor_with_availability(&config, None, Some(availability.clone()))
                    .unwrap();
            assert_eq!(result.terminal_state, TerminalState::Unavailable);
            assert_eq!(evidence.provider_started, Some(false));
            assert_eq!(evidence.availability, availability);
        }
    }

    #[test]
    fn prompt_lease_retains_ownership_until_confirmed_release() {
        let root = tempfile::tempdir().unwrap();
        let prompt = root.path().join("prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        let mut lease =
            acquire_prompt_writer_lease(root.path(), &prompt, None, "owner-retained").unwrap();
        let lock = lease.lock_path.clone();
        lease.retain();
        drop(lease);
        assert!(lock.exists());
        assert!(acquire_prompt_writer_lease(root.path(), &prompt, None, "owner-retry").is_err());
    }

    #[test]
    fn validated_receipt_snapshot_preserves_exact_bytes_and_digest() {
        let root = tempfile::tempdir().unwrap();
        let receipt = root.path().join("receipt.md");
        let bytes = b"validated receipt\n";
        std::fs::write(&receipt, bytes).unwrap();
        let prepared = PreparedReceipt {
            path: receipt,
            lock_path: root.path().join("lease"),
            release_on_drop: false,
        };
        let snapshot = validated_receipt_snapshot(&prepared, 1024)
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.bytes, bytes);
        assert_eq!(snapshot.sha256, format!("{:x}", Sha256::digest(bytes)));
    }

    #[test]
    fn receipt_snapshot_limit_accepts_default_and_valid_integer_bounds_only() {
        assert_eq!(
            parse_receipt_snapshot_limit_value(&serde_json::json!({})).unwrap(),
            1_048_576
        );
        assert_eq!(
            parse_receipt_snapshot_limit_value(&serde_json::json!({"receiptSnapshotMaxBytes": 1}))
                .unwrap(),
            1
        );
        assert_eq!(
            parse_receipt_snapshot_limit_value(
                &serde_json::json!({"receiptSnapshotMaxBytes": 16_777_216})
            )
            .unwrap(),
            16_777_216
        );
        for invalid in [
            "0",
            "-1",
            "1.5",
            "18446744073709551616",
            "16777217",
            "null",
            "\"1\"",
        ] {
            let parsed: serde_json::Value =
                serde_json::from_str(&format!("{{\"receiptSnapshotMaxBytes\":{invalid}}}"))
                    .unwrap();
            assert!(
                parse_receipt_snapshot_limit_value(&parsed).is_err(),
                "accepted {invalid}"
            );
        }
        assert!(serde_json::from_str::<serde_json::Value>("{").is_err());
    }

    #[test]
    fn receipt_snapshot_enforces_exact_cap_and_rejects_growth_past_cap() {
        let root = tempfile::tempdir().unwrap();
        let receipt = root.path().join("receipt.md");
        let prepared = PreparedReceipt {
            path: receipt.clone(),
            lock_path: root.path().join("lease"),
            release_on_drop: false,
        };
        std::fs::write(&receipt, b"1234").unwrap();
        let exact = validated_receipt_snapshot(&prepared, 4).unwrap().unwrap();
        assert_eq!(exact.bytes, b"1234");
        std::fs::write(&receipt, b"12345").unwrap();
        assert!(validated_receipt_snapshot(&prepared, 4).is_err());
        assert!(reject_oversized_existing_receipt(&prepared, 4).is_err());
    }

    #[test]
    fn readiness_probe_success_is_quick_and_timeout_bounds_child_and_inherited_pipes() {
        #[cfg(windows)]
        let quick = {
            let mut command = Command::new("cmd");
            command.args(["/C", "echo probe-ok"]);
            command
        };
        #[cfg(not(windows))]
        let quick = {
            let mut command = Command::new("sh");
            command.args(["-c", "printf probe-ok"]);
            command
        };
        // A successful probe returns when the child exits, not when the timeout expires.
        // The timeout is generous so a slow spawn on a loaded machine cannot fail the test,
        // while an implementation that waited out the timeout would still exceed the bound.
        let started = Instant::now();
        assert!(bounded_probe_command(quick, Duration::from_secs(10))
            .unwrap()
            .starts_with("probe-ok"));
        assert!(started.elapsed() < Duration::from_secs(5));

        #[cfg(windows)]
        let slow = {
            let mut command = Command::new("cmd");
            command.args(["/C", "ping -n 21 127.0.0.1 >nul"]);
            command
        };
        #[cfg(not(windows))]
        let slow = {
            let mut command = Command::new("sh");
            command.args(["-c", "sleep 20"]);
            command
        };
        // The child runs about 20 seconds. Stopping it at the 300 ms timeout must finish well
        // before it would exit by itself. Tearing down the process tree starts helper processes,
        // which takes up to several seconds on a slow Windows host, so the bound is 10 seconds.
        let started = Instant::now();
        let result = bounded_probe_command(slow, Duration::from_millis(300));
        assert!(result.unwrap_err().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(10));

        let mut inherited = Command::new(std::env::current_exe().unwrap());
        inherited
            .args([
                "--exact",
                "dispatch::dispatch_evidence_contract::inherited_pipe_probe_fixture",
                "--nocapture",
            ])
            .env("GAL_DISPATCH_PROBE_PARENT", "1");
        let started = Instant::now();
        let inherited_result = bounded_probe_command(inherited, Duration::from_millis(300));
        assert!(
            inherited_result
                .as_ref()
                .unwrap_err()
                .contains("pipe drain timed out"),
            "inherited-pipe fixture did not reach bounded drain: {inherited_result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(7));
    }

    #[test]
    fn inherited_pipe_probe_fixture() {
        if std::env::var_os("GAL_DISPATCH_PROBE_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(3));
        } else if std::env::var_os("GAL_DISPATCH_PROBE_PARENT").is_some() {
            let executable = std::env::current_exe().unwrap();
            let mut child = Command::new(executable)
                .args([
                    "--exact",
                    "dispatch::dispatch_evidence_contract::inherited_pipe_probe_fixture",
                    "--nocapture",
                ])
                .env("GAL_DISPATCH_PROBE_CHILD", "1")
                .spawn()
                .unwrap();
            std::thread::spawn(move || child.wait());
        }
    }

    #[test]
    fn attempt_tokens_are_distinct_in_started_and_final_logs() {
        let root = tempfile::tempdir().unwrap();
        let workdir = root.path();
        #[cfg(windows)]
        let (executor, executor_args) = ("cmd", vec!["/C".into(), "exit 0".into()]);
        #[cfg(not(windows))]
        let (executor, executor_args) = ("sh", vec!["-c".into(), "exit 0".into()]);
        let config = SpawnConfig {
            executor: executor.into(),
            executor_args,
            spec: String::new(),
            workdir: workdir.into(),
            timeout_secs: 5,
            task_id: "contract".into(),
            phase: "test".into(),
            actual_model: String::new(),
            log_dir: workdir.join("logs"),
            receipt_path: None,
            contract_provenance: None,
        };
        let (first, first_evidence) = spawn_executor_with_context(
            &config,
            Some(&AttemptContext {
                attempt_token: Some("attempt-alpha".into()),
                canonical_prompt: None,
                evidence_contract: EvidenceContract::V1,
                ..AttemptContext::default()
            }),
        )
        .unwrap();
        let (second, second_evidence) = spawn_executor_with_context(
            &config,
            Some(&AttemptContext {
                attempt_token: Some("attempt-beta".into()),
                canonical_prompt: None,
                evidence_contract: EvidenceContract::V1,
                ..AttemptContext::default()
            }),
        )
        .unwrap();
        assert_ne!(first.log_path, second.log_path);
        for (path, token, evidence) in [
            (first.log_path, "attempt-alpha", first_evidence),
            (second.log_path, "attempt-beta", second_evidence),
        ] {
            let log = std::fs::read_to_string(path).unwrap();
            assert!(log.contains(&format!("attempt_id:       {token}")));
            assert_eq!(evidence.provider_started, Some(true));
        }
    }
}
