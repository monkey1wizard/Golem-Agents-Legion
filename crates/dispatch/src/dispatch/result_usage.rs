use super::*;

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
pub(super) fn usage_evidence_id(executor: &str, source: &str, stdout: &str) -> String {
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
pub(super) fn collect_dispatch_usage(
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
pub(super) fn collect_dispatch_quota(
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
pub(super) fn attempt_argv(executor: &str, launch: &Path, args: &[String]) -> Vec<String> {
    let mut argv = args.to_vec();
    if executor == "claude" && claude_version_supports_stream_json(launch) {
        executors::claude::enable_stream_json(&mut argv);
    }
    argv
}

/// Longest wait for `claude --version` before the probe kills it and reads the version as unsupported.
pub(super) const CLAUDE_VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads `claude --version` from the resolved executable. Any failure, including a probe that
/// outlives its timeout, reads as unsupported.
pub(super) fn claude_version_supports_stream_json(launch: &Path) -> bool {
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
pub(super) fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}
