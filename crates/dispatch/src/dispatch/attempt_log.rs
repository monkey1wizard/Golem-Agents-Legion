use super::*;

/// Build the collision-safe log file path:
/// `<log_dir>/<epoch_secs>-<subsec_nanos>-<attempt_seq>-<task>-<phase>-<executor>.log`
///
/// Two attempts sharing the same `task_id`/`phase`/`executor` — even triggered in
/// rapid back-to-back retries — never collide: `attempt_seq` is a per-process
/// monotonic counter that always advances, independent of wall-clock resolution.
pub(super) fn build_log_path(
    log_dir: &Path,
    task_id: &str,
    phase: &str,
    executor: &str,
) -> PathBuf {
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
pub(super) fn unique_attempt_token() -> String {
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
pub(super) fn sanitize_header_value(value: &str) -> String {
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
pub(super) fn render_contract_header(provenance: &Option<ContractProvenance>) -> String {
    match provenance {
        None => String::new(),
        Some(p) => format!(
            "contract:        {}\ncontract_source: {}\n",
            sanitize_header_value(&p.path.to_string_lossy()),
            sanitize_header_value(&p.source),
        ),
    }
}

pub(super) fn sanitize_log_component(value: &str) -> String {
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
pub(super) fn write_started_marker_with_attempt(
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
pub(super) fn write_started_marker_with_contract(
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
    host_attempt_log_header_with(state, terminal_state, session_id, &[])
}

/// Like [`host_attempt_log_header`], with `extra` header fields written after `session_id`.
pub(crate) fn host_attempt_log_header_with(
    state: &crate::host_attempt_state::HostAttemptState,
    terminal_state: &str,
    session_id: Option<&str>,
    extra: &[(&str, &str)],
) -> String {
    let extra = extra
        .iter()
        .map(|(key, value)| {
            format!(
                "{}: {}\n",
                sanitize_header_value(key),
                sanitize_header_value(value)
            )
        })
        .collect::<String>();
    let host = sanitize_header_value(&state.host);
    let attempt = sanitize_header_value(&state.attempt_id);
    let phase = sanitize_header_value(&state.phase);
    let task = sanitize_header_value(&state.task);
    let branch = sanitize_header_value(&git_current_branch());
    let head = sanitize_header_value(&git_head_short());
    let session = sanitize_header_value(session_id.unwrap_or("none"));
    format!(
        "GAL-DISPATCH-LOG v1\ntimestamp_start: {}\nattempt_id:       {}\ntimestamp_end:   \nduration_ms:     \nexecutor:        host-subagent\nhost: {}\nphase:           {}\ntask_id:         {}\ngit_branch:      {}\ngit_head:        {}\nexit_code:       none\ntier:            {}\ntier_source:     {}\nmodel_policy_reason: {}\nactual_model:    {}\nactual_effort:   {}\nmodel_tier_applied: {}\nterminal_state:  {}\nsession_id:      {}\n{}---STDOUT---\n\n---STDERR---\n\n",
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
        session,
        extra
    )
}

pub(super) fn working_tree_diff_sha256(workdir: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["diff", "--binary", "HEAD"])
        .current_dir(workdir)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(format!("{:x}", Sha256::digest(output.stdout)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessOwnership {
    Live,
    Dead,
    Unknown,
}

/// Determine whether `pid` (optionally bound to `recorded_birth`) is still running, dead, or unknown.
pub fn process_ownership(pid: u32, recorded_birth: Option<&str>) -> ProcessOwnership {
    let observed = process_birth_identity(pid);
    if observed.is_some() && observed.as_deref() == recorded_birth {
        return ProcessOwnership::Live;
    }
    if observed.is_some() {
        return ProcessOwnership::Unknown;
    }
    #[cfg(target_os = "linux")]
    if std::path::Path::new("/proc").join(pid.to_string()).exists() {
        return ProcessOwnership::Unknown;
    }
    #[cfg(target_os = "windows")]
    {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output();
        match output {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                if text.lines().any(|line| {
                    line.split(',')
                        .nth(1)
                        .is_some_and(|v| v.trim_matches('"') == pid.to_string())
                }) {
                    ProcessOwnership::Unknown
                } else {
                    ProcessOwnership::Dead
                }
            }
            _ => ProcessOwnership::Unknown,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    return ProcessOwnership::Unknown;
    #[cfg(target_os = "linux")]
    ProcessOwnership::Dead
}

pub(crate) fn parse_routed_token(token: &str) -> Option<(u32, u128)> {
    let (pid_str, nanos_str) = token.split_once('-')?;
    if pid_str.is_empty()
        || nanos_str.is_empty()
        || nanos_str.contains('-')
        || !pid_str.bytes().all(|b| b.is_ascii_digit())
        || !nanos_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let pid = pid_str.parse::<u32>().ok().filter(|pid| *pid > 0)?;
    let nanos = nanos_str.parse::<u128>().ok()?;
    Some((pid, nanos))
}

pub(crate) fn parse_log_header_field(content: &str, key: &str) -> Option<String> {
    content
        .lines()
        .take_while(|line| *line != "---STDOUT---")
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.trim() == key)
                .map(|(_, value)| value.trim().to_string())
        })
}

pub(crate) fn rewrite_started_log_abandoned(
    content: &str,
    token: &str,
    audit_rel: &str,
) -> Result<String, String> {
    if parse_log_header_field(content, "attempt_id").as_deref() != Some(token) {
        return Err("attempt log attempt_id mismatch".to_owned());
    }
    if parse_log_header_field(content, "terminal_state").as_deref() != Some("started") {
        return Err("attempt log terminal_state is not started".to_owned());
    }
    let mut out = String::with_capacity(content.len() + 96);
    let mut in_header = true;
    let mut replaced = false;
    for segment in content.split_inclusive('\n') {
        let line_no_eol = segment.trim_end_matches(['\r', '\n']);
        let eol = &segment[line_no_eol.len()..];
        if in_header && line_no_eol == "---STDOUT---" {
            in_header = false;
        }
        if in_header
            && !replaced
            && line_no_eol.split_once(':').is_some_and(|(name, value)| {
                name.trim() == "terminal_state" && value.trim() == "started"
            })
        {
            out.push_str("terminal_state:  abandoned");
            out.push_str(if eol.is_empty() { "\n" } else { eol });
            out.push_str("prior_terminal_state: started");
            out.push_str(if eol.is_empty() { "\n" } else { eol });
            out.push_str("routed_recovery_audit: ");
            out.push_str(&sanitize_header_value(audit_rel));
            out.push_str(eol);
            replaced = true;
        } else {
            out.push_str(segment);
        }
    }
    if !replaced {
        return Err("attempt log missing started terminal_state line".to_owned());
    }
    Ok(out)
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

pub(super) fn git_head_full(workdir: &Path) -> String {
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
pub(super) fn unsupported_observation(executor: &str, reason: &str) -> UsageObservation {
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
pub(super) fn usage_log_block(usage: &DispatchUsage, executor: &str) -> String {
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
pub(super) fn write_log(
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

pub(super) fn write_log_with_attempt(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
) -> Result<(), DispatchError> {
    write_log_with_attempt_and_replace(path, cfg, timing, result, |temporary, destination| {
        std::fs::rename(temporary, destination)
    })
}

pub(super) fn write_log_with_attempt_and_replace<F>(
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

pub(super) fn write_log_with_attempt_and_replace_headers<F>(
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

pub(super) fn write_log_with_host<F>(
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
pub(super) fn extract_session_id_generic(stdout: &str) -> Option<String> {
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

pub(super) fn looks_like_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[3].len() == 4
        && parts[4].len() == 12
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

pub(super) fn utc_now_iso8601() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("epoch+{secs}s") // placeholder until chrono is added
}

pub(super) fn git_current_branch() -> String {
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

pub(super) fn git_head_short() -> String {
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
