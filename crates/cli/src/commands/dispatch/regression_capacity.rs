use super::*;
use pipeline::phase_failure::PhaseFailure;
use test_engine::operation_record::{
    build_operation_claim, build_operation_result, build_operation_terminal,
    operation_attempt_path, operation_create_file, operation_sha256,
};

pub(in crate::commands) use test_engine::regression::*;

pub(in crate::commands) struct RegressionDriver {
    pub skip_regressions: bool,
    pub(super) attempt: pipeline::coordinator::ActiveAttempt,
    pub(super) revision: u64,
    pub(super) provider_not_launched: bool,
    pub(super) failure: Option<PhaseFailure>,
    pub(super) pending: Vec<(PathBuf, serde_json::Value)>,
    fix: Option<FixOperation>,
    pub(in crate::commands) fix_successor: Option<RecoverySuccessor>,
    pub(in crate::commands) fix_release: Option<FixReplayRelease>,
    pub(super) fix_fingerprint: Option<String>,
}

impl RegressionDriver {
    pub(in crate::commands) fn new(
        attempt: pipeline::coordinator::ActiveAttempt,
        revision: u64,
    ) -> Self {
        Self {
            attempt,
            revision,
            skip_regressions: false,
            provider_not_launched: true,
            failure: None,
            pending: Vec::new(),
            fix: None,
            fix_successor: None,
            fix_release: None,
            fix_fingerprint: None,
        }
    }

    /// The stable authority fingerprint of the last fix dispatch.
    pub(in crate::commands) fn dispatched_fix_fingerprint(&self) -> Option<&str> {
        self.fix_fingerprint.as_deref()
    }

    /// Kind of the last failed phase exit, or `None` after a success.
    pub(in crate::commands) fn phase_failure(&self) -> Option<&PhaseFailure> {
        self.failure.as_ref()
    }

    pub(in crate::commands) fn attempt_phase(&self) -> &str {
        &self.attempt.phase
    }

    /// Claim the fix operation before the authority fingerprint is consumed.
    /// A recovery successor reuses the lineage of its predecessor and must
    /// carry the same operation key.
    pub(super) fn begin_fix_operation(
        &mut self,
        workdir: &Path,
        source: &Path,
        task: &str,
        binding: serde_json::Value,
        host: bool,
    ) -> Result<(), String> {
        use std::io::Write;
        let key = operation_key(&binding)?;
        let recovery = self.fix_successor.clone();
        if recovery
            .as_ref()
            .is_some_and(|identity| identity.operation_key != key)
        {
            return Err("fix authority or baseline differs from the predecessor operation".into());
        }
        static NEXT_FIX_ATTEMPT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_FIX_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let attempt = recovery
            .as_ref()
            .map(|identity| identity.attempt_id.clone())
            .unwrap_or_else(|| format!("{}-{stamp}-{sequence}", std::process::id()));
        let attempt_dir = workdir.join(operation_attempt_path(source, task, &key, &attempt)?);
        if recovery.is_some() {
            std::fs::create_dir(&attempt_dir).map_err(|e| e.to_string())?;
        }
        let lineage = recovery
            .as_ref()
            .map(|identity| identity.original_lineage_id.clone())
            .unwrap_or_else(|| attempt.clone());
        let predecessor = recovery
            .as_ref()
            .map(|identity| identity.predecessor_attempt_id.clone());
        let mut common = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":attempt,"original_lineage_id":lineage,"predecessor_attempt_id":predecessor});
        common["owner"] = serde_json::json!({"pid":std::process::id(),"process_birth":dispatch::dispatch::process_birth_identity(std::process::id())});
        common["driver_attempt"] = serde_json::json!(self.attempt);
        common["coordinator_revision"] = serde_json::json!(self.revision);
        let claim = build_operation_claim(&common)?;
        let mut file = operation_create_file(&attempt_dir, "claim.json")?;
        file.write_all(&claim)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        let mut base = common;
        for field in ["owner", "driver_attempt", "coordinator_revision"] {
            base.as_object_mut().unwrap().remove(field);
        }
        self.fix = Some(FixOperation {
            attempt_dir,
            base,
            claim_sha256: operation_sha256(&claim),
            started: std::time::Instant::now(),
            crossed: false,
            host,
        });
        #[cfg(test)]
        recovery_stage("fix claim saved")?;
        Ok(())
    }

    /// Record that the provider launch or the host OPEN begins. From here on
    /// a missing terminal fact never proves that the fix did not start.
    pub(super) fn mark_fix_boundary(&mut self) {
        if let Some(fix) = self.fix.as_mut() {
            fix.crossed = true;
            self.provider_not_launched = false;
        }
    }

    /// Publish the result of the fix operation. A fix that stopped before the
    /// boundary is the only one recorded as not started.
    pub(super) fn finish_fix_operation(&mut self, succeeded: bool) -> Result<(), String> {
        use std::io::Write;
        let Some(fix) = self.fix.take() else {
            return Ok(());
        };
        let outcome = match (fix.crossed, succeeded) {
            (false, false) => {
                serde_json::json!({"kind":"not_started","stage":"pre_provider","error":"the fix stopped before the provider boundary","provider_not_launched":true})
            }
            (true, true) if !fix.host => serde_json::json!({"kind":"exited","code":0}),
            (crossed, _) => {
                serde_json::json!({"kind":"unknown","stage":if crossed {"provider_boundary"} else {"pre_provider"},"error":if crossed {"the provider boundary was crossed"} else {"the fix returned without reaching the provider boundary"}})
            }
        };
        let mut record = fix.base.clone();
        record["record_kind"] = "result".into();
        record["claim_sha256"] = fix.claim_sha256.clone().into();
        record["started_sha256"] = serde_json::Value::Null;
        record["outcome"] = outcome;
        record["duration_ms"] = (fix.started.elapsed().as_millis() as u64).into();
        record["stdout"] = serde_json::Value::Null;
        record["stderr"] = serde_json::Value::Null;
        let bytes = build_operation_result(&record)?;
        let mut file = operation_create_file(&fix.attempt_dir, "result.json")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        #[cfg(test)]
        recovery_stage("fix result saved")?;
        let mut terminal = fix.base;
        terminal["record_kind"] = "terminal".into();
        terminal["claim_sha256"] = fix.claim_sha256.into();
        terminal["started_sha256"] = serde_json::Value::Null;
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        terminal["driver_closure"] = serde_json::Value::Null;
        self.pending.push((fix.attempt_dir, terminal));
        Ok(())
    }

    pub(in crate::commands) fn close(self, closed_revision: u64) -> Result<(), String> {
        use std::io::Write;
        for (directory, mut terminal) in self.pending {
            terminal["driver_closure"] = serde_json::json!({"driver_attempt":self.attempt,"closed_revision":closed_revision,"provider_not_launched":self.provider_not_launched});
            let bytes = build_operation_terminal(&terminal)?;
            let mut file = operation_create_file(&directory, "terminal.json")?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

impl OperationDriver for RegressionDriver {
    fn driver_attempt(&self) -> &pipeline::coordinator::ActiveAttempt {
        &self.attempt
    }

    fn coordinator_revision(&self) -> u64 {
        self.revision
    }

    fn defer_terminal(&mut self, attempt_dir: PathBuf, terminal: serde_json::Value) {
        self.pending.push((attempt_dir, terminal));
    }
}

pub(super) fn bounded_binding(
    root: &Path,
    source: &Path,
    task: &str,
    body: &str,
    run: &str,
    execution: &str,
    commit: &str,
    argv: &[String],
    inputs: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({"schema_version":1,
        "canonical_worktree":std::fs::canonicalize(root).map_err(|e| e.to_string())?.to_string_lossy(),
        "canonical_prompt_path":std::fs::canonicalize(source).map_err(|e| e.to_string())?.to_string_lossy(),
        "plan_scope":resolve_scope(source)?,"run_id":run,"task_id":task,"phase":"test","commit":commit,
        "prompt_sha256":operation_sha256(body.as_bytes()),"execution_binding_sha256":execution,
        "baseline_sha256":operation_sha256(commit.as_bytes()),
        "authority":{"kind":"regression","argv":argv,"acceptance_sha256":operation_sha256(&serde_json::to_vec(inputs).map_err(|e| e.to_string())?)}}))
}

/// Same-run baseline reuse references the original immutable owner. It never
/// rewrites the original task binding or manufactures a second execution result.
pub(super) fn write_regression_reference(
    directory: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let digest = name
        .strip_prefix("baseline-reference-")
        .or_else(|| name.strip_prefix("bounded-selection-"))
        .and_then(|name| name.strip_suffix(".json"))
        .ok_or("invalid regression reference name")?;
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid regression reference digest".into());
    }
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let path = directory.join(name);
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => file
            .write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::read(path).map_err(|e| e.to_string())? == bytes {
                Ok(())
            } else {
                Err("immutable regression reference changed".into())
            }
        }
        Err(e) => Err(e.to_string()),
    }
}
