use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedLeasePlan {
    pub lock_path: PathBuf,
    pub raw_text: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedLogPlan {
    pub log_path: PathBuf,
    pub raw_bytes: Vec<u8>,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedAbandonPlan {
    pub workdir: PathBuf,
    pub prompt: PathBuf,
    pub scope: String,
    pub task: String,
    pub phase: String,
    pub token: String,
    pub pid: u32,
    pub log: Option<RoutedLogPlan>,
    pub prompt_lease: Option<RoutedLeasePlan>,
    pub receipt_leases: Vec<RoutedLeasePlan>,
    pub other_prompt_lease_owner: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RoutedAbandonError {
    #[error("invalid routed attempt token '{0}'; expected <pid>-<nanos>")]
    InvalidToken(String),
    #[error("{0}")]
    Refused(String),
    #[error("routed abandon I/O failed: {0}")]
    Io(String),
}

pub(super) fn path_is_under_dir(path: &Path, dir: &Path) -> bool {
    let norm_path = crate::dispatch::normalize_lexical(path);
    let norm_dir = crate::dispatch::normalize_lexical(dir);
    #[cfg(windows)]
    {
        let norm = |p: &Path| {
            let s = p.to_string_lossy();
            let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
            s.replace('\\', "/").to_ascii_lowercase()
        };
        let p = norm(&norm_path);
        let d = norm(&norm_dir);
        p == d || p.starts_with(&format!("{}/", d.trim_end_matches('/')))
    }
    #[cfg(not(windows))]
    {
        norm_path.starts_with(&norm_dir)
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}

pub(super) fn validate_prompt_writer_lease(
    lock_path: &Path,
    canonical_prompt: &Path,
    canonical_workdir: &Path,
    scope_dir: &Path,
    token: &str,
    pid: u32,
) -> Result<(Option<RoutedLeasePlan>, Option<String>), RoutedAbandonError> {
    crate::dispatch::reject_link_components_absolute(lock_path)
        .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
    let meta = match std::fs::symlink_metadata(lock_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => return Err(RoutedAbandonError::Io(e.to_string())),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RoutedAbandonError::Refused(format!(
            "prompt writer lease '{}' is not a regular file",
            lock_path.display()
        )));
    }
    let raw_bytes = std::fs::read(lock_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    let raw_text = String::from_utf8(raw_bytes.clone()).map_err(|_| {
        RoutedAbandonError::Refused("prompt writer lease is not valid UTF-8".to_owned())
    })?;
    let record = crate::dispatch::exact_lease_record(
        &raw_text,
        &[
            "owner_token",
            "prompt",
            "workdir",
            "receipt",
            "dispatcher_pid",
            "start_identity",
        ],
    )
    .map_err(|_| RoutedAbandonError::Refused("prompt writer lease is malformed".to_owned()))?;
    if !crate::dispatch::recovery_path_matches(
        record.get("prompt").map(String::as_str),
        canonical_prompt,
    ) || !crate::dispatch::recovery_path_matches(
        record.get("workdir").map(String::as_str),
        canonical_workdir,
    ) {
        return Err(RoutedAbandonError::Refused(
            "prompt writer lease prompt or workdir does not match this scope".to_owned(),
        ));
    }
    let recorded_owner = record.get("owner_token").ok_or_else(|| {
        RoutedAbandonError::Refused("prompt writer lease missing owner_token".into())
    })?;
    if recorded_owner != token {
        return Ok((None, Some(recorded_owner.clone())));
    }
    let recorded_pid = record
        .get("dispatcher_pid")
        .and_then(|value| value.parse::<u32>().ok());
    let start_ok = record
        .get("start_identity")
        .and_then(|identity| identity.split_once(':'))
        .is_some_and(|(id_pid, ts)| !ts.is_empty() && id_pid.parse::<u32>().ok() == Some(pid));
    if recorded_pid != Some(pid) || !start_ok {
        return Err(RoutedAbandonError::Refused(
            "prompt writer lease dispatcher_pid or start_identity does not match token".to_owned(),
        ));
    }
    if let Some(receipt) = record.get("receipt").filter(|r| !r.is_empty()) {
        if !path_is_under_dir(Path::new(receipt), scope_dir) {
            return Err(RoutedAbandonError::Refused(
                "prompt writer lease receipt is outside this plan scope".to_owned(),
            ));
        }
    }
    Ok((
        Some(RoutedLeasePlan {
            lock_path: lock_path.to_path_buf(),
            raw_text,
            sha256: sha256_hex(&raw_bytes),
        }),
        None,
    ))
}

pub(super) fn validate_receipt_lease(
    lock_path: &Path,
    scope_dir: &Path,
    token: &str,
) -> Result<Option<RoutedLeasePlan>, RoutedAbandonError> {
    crate::dispatch::reject_link_components_absolute(lock_path)
        .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
    let meta =
        std::fs::symlink_metadata(lock_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RoutedAbandonError::Refused(format!(
            "receipt lease '{}' is not a regular file",
            lock_path.display()
        )));
    }
    let raw_bytes = std::fs::read(lock_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    let raw_text = String::from_utf8(raw_bytes.clone())
        .map_err(|_| RoutedAbandonError::Refused("receipt lease is not valid UTF-8".to_owned()))?;
    let record = crate::dispatch::exact_lease_record(&raw_text, &["receipt", "owner_token"])
        .map_err(|_| {
            RoutedAbandonError::Refused(format!(
                "receipt lease '{}' is malformed",
                lock_path.display()
            ))
        })?;
    if record.get("owner_token").map(String::as_str) != Some(token) {
        return Ok(None);
    }
    let recorded_receipt = record
        .get("receipt")
        .filter(|r| !r.is_empty())
        .ok_or_else(|| RoutedAbandonError::Refused("receipt lease missing receipt".to_owned()))?;
    if !path_is_under_dir(Path::new(recorded_receipt), scope_dir) {
        return Err(RoutedAbandonError::Refused(format!(
            "receipt lease '{}' targets '{}' outside plan scope",
            lock_path.display(),
            recorded_receipt
        )));
    }
    let expected_name = format!(
        "{:016x}.lock",
        crate::dispatch::receipt_lock_hash(Path::new(recorded_receipt))
    );
    if lock_path.file_name().and_then(|n| n.to_str()) != Some(expected_name.as_str()) {
        return Err(RoutedAbandonError::Refused(format!(
            "receipt lease '{}' hash does not match recorded receipt",
            lock_path.display()
        )));
    }
    Ok(Some(RoutedLeasePlan {
        lock_path: lock_path.to_path_buf(),
        raw_text,
        sha256: sha256_hex(&raw_bytes),
    }))
}

/// Plans the abandon of one routed attempt. A token with no started log and no lease is refused.
pub fn plan_routed_abandon(
    workdir: &Path,
    prompt: &Path,
    scope: &str,
    task: &str,
    phase: &str,
    token: &str,
) -> Result<RoutedAbandonPlan, RoutedAbandonError> {
    plan_routed_abandon_inner(workdir, prompt, scope, task, phase, token, false)
}

/// Like `plan_routed_abandon`, but a token with no started log and no lease gives an empty plan.
/// The caller must then prove from the scope custody that the dead dispatcher owned it. Without
/// that proof the caller refuses with `RoutedAbandonPlan::no_artifact_error`.
pub fn plan_routed_abandon_or_custody_only(
    workdir: &Path,
    prompt: &Path,
    scope: &str,
    task: &str,
    phase: &str,
    token: &str,
) -> Result<RoutedAbandonPlan, RoutedAbandonError> {
    plan_routed_abandon_inner(workdir, prompt, scope, task, phase, token, true)
}

impl RoutedAbandonPlan {
    /// Whether the plan holds no log and no lease, so only the scope custody is left to reclaim.
    pub fn is_custody_only(&self) -> bool {
        self.log.is_none() && self.prompt_lease.is_none() && self.receipt_leases.is_empty()
    }

    /// The refusal for a token that has no started log, no lease and no custody of its own.
    pub fn no_artifact_error(&self) -> RoutedAbandonError {
        no_artifact_error(&self.token)
    }
}

fn no_artifact_error(token: &str) -> RoutedAbandonError {
    RoutedAbandonError::Refused(format!(
        "routed abandon refused: no started log or scope lease found for token '{token}'"
    ))
}

fn plan_routed_abandon_inner(
    workdir: &Path,
    prompt: &Path,
    scope: &str,
    task: &str,
    phase: &str,
    token: &str,
    allow_custody_only: bool,
) -> Result<RoutedAbandonPlan, RoutedAbandonError> {
    let (pid, _) = crate::dispatch::parse_routed_token(token)
        .ok_or_else(|| RoutedAbandonError::InvalidToken(token.to_owned()))?;
    let canonical_workdir = std::fs::canonicalize(workdir)
        .map_err(|e| RoutedAbandonError::Refused(format!("workdir unavailable: {e}")))?;
    let prompt_abs = crate::dispatch::absolute_lexical(prompt)
        .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
    crate::dispatch::reject_link_components_absolute(&prompt_abs)
        .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
    let canonical_prompt = std::fs::canonicalize(&prompt_abs)
        .map_err(|e| RoutedAbandonError::Refused(format!("prompt unavailable: {e}")))?;
    let scope_dir = canonical_workdir.join(".dev/pipeline").join(scope);
    for forbidden in ["coordinator.json", ".coordinator-revision-lock"] {
        match std::fs::symlink_metadata(scope_dir.join(forbidden)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(RoutedAbandonError::Refused(format!(
                    "routed abandon refused: '{forbidden}' exists in scope '{scope}'"
                )));
            }
            Err(e) => return Err(RoutedAbandonError::Io(e.to_string())),
        }
    }
    if crate::dispatch::process_ownership(pid, None) != crate::dispatch::ProcessOwnership::Dead {
        return Err(RoutedAbandonError::Refused(format!(
            "routed abandon refused: dispatcher pid {pid} is still running or ownership is unknown"
        )));
    }
    let mut matching_logs = Vec::new();
    let scope_entries = match std::fs::read_dir(&scope_dir) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(RoutedAbandonError::Io(e.to_string())),
    };
    if let Some(entries) = scope_entries {
        for entry in entries {
            let entry = entry.map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".operation-custody") || name == "test-run" || name == ".locks" {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let mut log_candidates = Vec::new();
            for sub in
                std::fs::read_dir(&path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?
            {
                let sub = sub
                    .map_err(|e| RoutedAbandonError::Io(e.to_string()))?
                    .path();
                if sub.extension().and_then(|e| e.to_str()) == Some("log") {
                    log_candidates.push(sub);
                }
            }
            let host_dir = path.join("host-attempts");
            if host_dir.is_dir() {
                for sub in std::fs::read_dir(&host_dir)
                    .map_err(|e| RoutedAbandonError::Io(e.to_string()))?
                {
                    let sub = sub
                        .map_err(|e| RoutedAbandonError::Io(e.to_string()))?
                        .path();
                    if sub
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".log.md"))
                    {
                        log_candidates.push(sub);
                    }
                }
            }
            log_candidates.sort();
            for log_path in log_candidates {
                crate::dispatch::reject_link_components_absolute(&log_path)
                    .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
                let bytes =
                    std::fs::read(&log_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
                let text = String::from_utf8_lossy(&bytes);
                if crate::dispatch::parse_log_header_field(&text, "attempt_id").as_deref()
                    == Some(token)
                {
                    matching_logs.push((log_path, bytes));
                }
            }
        }
    }
    if matching_logs.len() > 1 {
        return Err(RoutedAbandonError::Refused(format!(
            "routed abandon refused: multiple logs share attempt_id '{token}'"
        )));
    }
    let log = match matching_logs.pop() {
        Some((log_path, raw_bytes)) => {
            let text = std::str::from_utf8(&raw_bytes).map_err(|_| {
                RoutedAbandonError::Refused("attempt log is not valid UTF-8".to_owned())
            })?;
            if crate::dispatch::parse_log_header_field(text, "executor").as_deref()
                == Some("host-subagent")
                || crate::dispatch::parse_log_header_field(text, "host").is_some()
            {
                return Err(RoutedAbandonError::Refused(
                    "routed abandon refused: attempt log belongs to host-subagent".to_owned(),
                ));
            }
            if crate::dispatch::parse_log_header_field(text, "task_id").as_deref() != Some(task)
                || crate::dispatch::parse_log_header_field(text, "phase").as_deref() != Some(phase)
            {
                return Err(RoutedAbandonError::Refused(
                    "routed abandon refused: attempt log task_id or phase does not match"
                        .to_owned(),
                ));
            }
            if crate::dispatch::parse_log_header_field(text, "terminal_state").as_deref()
                != Some("started")
            {
                return Err(RoutedAbandonError::Refused(
                    "routed abandon refused: attempt log terminal_state is not started".to_owned(),
                ));
            }
            if let Some(plan_scope) = crate::dispatch::parse_log_header_field(text, "plan_scope") {
                if !crate::dispatch::recovery_path_matches(Some(&plan_scope), &canonical_prompt) {
                    return Err(RoutedAbandonError::Refused(
                        "routed abandon refused: attempt log plan_scope does not match prompt"
                            .to_owned(),
                    ));
                }
            }
            Some(RoutedLogPlan {
                log_path,
                sha256: sha256_hex(&raw_bytes),
                raw_bytes,
            })
        }
        None => None,
    };

    let lease_root = canonical_workdir.join(LEASE_ROOT);
    let prompt_lock = lease_root.join("prompt-writers").join(format!(
        "{:016x}.lock",
        crate::dispatch::receipt_lock_hash(&canonical_prompt)
    ));
    let (prompt_lease, other_prompt_lease_owner) = validate_prompt_writer_lease(
        &prompt_lock,
        &canonical_prompt,
        &canonical_workdir,
        &scope_dir,
        token,
        pid,
    )?;

    let mut receipt_leases = Vec::new();
    match std::fs::read_dir(&lease_root) {
        Ok(entries) => {
            let mut lock_paths = Vec::new();
            for entry in entries {
                let path = entry
                    .map_err(|e| RoutedAbandonError::Io(e.to_string()))?
                    .path();
                if path.extension().and_then(|e| e.to_str()) == Some("lock") {
                    lock_paths.push(path);
                }
            }
            lock_paths.sort();
            for lock_path in lock_paths {
                if let Some(lease) = validate_receipt_lease(&lock_path, &scope_dir, token)? {
                    receipt_leases.push(lease);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(RoutedAbandonError::Io(e.to_string())),
    }

    if !allow_custody_only && log.is_none() && prompt_lease.is_none() && receipt_leases.is_empty() {
        return Err(no_artifact_error(token));
    }

    Ok(RoutedAbandonPlan {
        workdir: canonical_workdir,
        prompt: canonical_prompt,
        scope: scope.to_owned(),
        task: task.to_owned(),
        phase: phase.to_owned(),
        token: token.to_owned(),
        pid,
        log,
        prompt_lease,
        receipt_leases,
        other_prompt_lease_owner,
    })
}

pub fn write_routed_abandon_audit(
    plan: &RoutedAbandonPlan,
    custody_owner: Option<&str>,
) -> Result<PathBuf, RoutedAbandonError> {
    let audit_dir = plan
        .workdir
        .join(".dev/pipeline")
        .join(&plan.scope)
        .join(&plan.task)
        .join("routed-recovery");
    crate::dispatch::reject_link_components_absolute(&audit_dir)
        .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
    std::fs::create_dir_all(&audit_dir).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = REMOTE_RECEIPT_LEASE_SEQ.fetch_add(1, Ordering::Relaxed);
    let audit_path = audit_dir.join(format!("abandon-{}-{nanos}-{seq}.json", plan.token));
    let payload = serde_json::json!({
        "schema_version": 1,
        "status": "planned",
        "token": plan.token,
        "scope": plan.scope,
        "task": plan.task,
        "phase": plan.phase,
        "pid": plan.pid,
        "custody_owner": custody_owner.map(|raw| serde_json::json!({
            "raw": raw,
            "sha256": sha256_hex(raw.as_bytes()),
        })),
        "log": plan.log.as_ref().map(|log| serde_json::json!({
            "path": log.log_path.to_string_lossy(),
            "sha256": log.sha256,
            "raw": String::from_utf8_lossy(&log.raw_bytes),
        })),
        "prompt_lease": plan.prompt_lease.as_ref().map(|lease| serde_json::json!({
            "path": lease.lock_path.to_string_lossy(),
            "sha256": lease.sha256,
            "raw": lease.raw_text,
        })),
        "receipt_leases": plan.receipt_leases.iter().map(|lease| serde_json::json!({
            "path": lease.lock_path.to_string_lossy(),
            "sha256": lease.sha256,
            "raw": lease.raw_text,
        })).collect::<Vec<_>>(),
    });
    let bytes =
        serde_json::to_vec_pretty(&payload).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    atomic_host_write(&audit_path, &bytes).map_err(RoutedAbandonError::Io)?;
    Ok(audit_path)
}

pub fn execute_routed_abandon(
    plan: &RoutedAbandonPlan,
    audit_path: &Path,
) -> Result<(), RoutedAbandonError> {
    if crate::dispatch::process_ownership(plan.pid, None) != crate::dispatch::ProcessOwnership::Dead
    {
        return Err(RoutedAbandonError::Refused(format!(
            "routed abandon refused: dispatcher pid {} is no longer dead",
            plan.pid
        )));
    }
    for lease in &plan.receipt_leases {
        crate::dispatch::reject_link_components_absolute(&lease.lock_path)
            .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
        let bytes =
            std::fs::read(&lease.lock_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
        if sha256_hex(&bytes) != lease.sha256 {
            return Err(RoutedAbandonError::Refused(format!(
                "receipt lease '{}' changed before removal",
                lease.lock_path.display()
            )));
        }
        std::fs::remove_file(&lease.lock_path)
            .map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    }
    if let Some(lease) = &plan.prompt_lease {
        crate::dispatch::reject_link_components_absolute(&lease.lock_path)
            .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
        let bytes =
            std::fs::read(&lease.lock_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
        if sha256_hex(&bytes) != lease.sha256 {
            return Err(RoutedAbandonError::Refused(format!(
                "prompt writer lease '{}' changed before removal",
                lease.lock_path.display()
            )));
        }
        std::fs::remove_file(&lease.lock_path)
            .map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    }
    if let Some(log_plan) = &plan.log {
        crate::dispatch::reject_link_components_absolute(&log_plan.log_path)
            .map_err(|e| RoutedAbandonError::Refused(e.to_string()))?;
        let bytes =
            std::fs::read(&log_plan.log_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
        if sha256_hex(&bytes) != log_plan.sha256 {
            return Err(RoutedAbandonError::Refused(format!(
                "attempt log '{}' changed before update",
                log_plan.log_path.display()
            )));
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            RoutedAbandonError::Refused("attempt log is not valid UTF-8".to_owned())
        })?;
        let audit_rel = audit_path
            .strip_prefix(&plan.workdir)
            .unwrap_or(audit_path)
            .to_string_lossy()
            .replace('\\', "/");
        let updated = crate::dispatch::rewrite_started_log_abandoned(text, &plan.token, &audit_rel)
            .map_err(RoutedAbandonError::Refused)?;
        atomic_host_write(&log_plan.log_path, updated.as_bytes())
            .map_err(RoutedAbandonError::Io)?;
    }
    let audit_bytes =
        std::fs::read(audit_path).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    let mut audit_json: serde_json::Value =
        serde_json::from_slice(&audit_bytes).map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    audit_json["status"] = serde_json::json!("completed");
    let updated_audit = serde_json::to_vec_pretty(&audit_json)
        .map_err(|e| RoutedAbandonError::Io(e.to_string()))?;
    atomic_host_write(audit_path, &updated_audit).map_err(RoutedAbandonError::Io)?;
    Ok(())
}
