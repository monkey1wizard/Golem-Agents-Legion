use super::*;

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

pub(super) fn summarize_stream(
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

pub(super) fn write_bounded_stream(
    summary: &BoundedStreamSummary,
    value: &str,
) -> Result<(), DispatchError> {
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
