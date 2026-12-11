//! The evidence that one pipeline command leaves about its own run: the coordinator state
//! and the working tree before and after, the invariants it checked, and the pipeline
//! operation it opened or ended.

use super::*;

pub(crate) struct PipelineObservation {
    pub(in crate::commands) common: PathBuf,
    pub run: RunAssociation,
    pub(in crate::commands) operation: String,
    pub(in crate::commands) plan_scope: Option<String>,
    receipt: Option<PathBuf>,
    coordinator: Option<PathBuf>,
    before: Value,
    pub(in crate::commands) worktree: PathBuf,
    changes_before: Value,
    request: Value,
    invariants: serde_json::Map<String, Value>,
    started: std::time::Instant,
}

fn coordinator_snapshot(path: &Path) -> Value {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(state) => json!({"status":"present", "state":state}),
            Err(error) => json!({"status":"malformed", "error":error.to_string()}),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({"status":"absent"}),
        Err(error) => json!({"status":"unavailable", "error":error.to_string()}),
    }
}

fn working_tree_changes(repo: &Path) -> Value {
    match std::process::Command::new("git")
        .current_dir(repo)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
    {
        Ok(output) if output.status.success() => match String::from_utf8(output.stdout) {
            Ok(text) => json!({"status":"observed", "porcelain":text}),
            Err(error) => json!({"status":"unavailable", "error":error.to_string()}),
        },
        Ok(output) => {
            json!({"status":"unavailable", "exit_code":output.status.code(),"stderr":String::from_utf8_lossy(&output.stderr)})
        }
        Err(error) => json!({"status":"unavailable", "error":error.to_string()}),
    }
}

impl PipelineObservation {
    pub(crate) fn start(repo: &Path, prompt: &Path, request: Value) -> Option<Self> {
        Self::start_inner(repo, Some(prompt), request)
    }

    pub(crate) fn unscoped(repo: &Path, request: Value) -> Option<Self> {
        Self::start_inner(repo, None, request)
    }

    fn start_inner(repo: &Path, prompt: Option<&Path>, request: Value) -> Option<Self> {
        let result = (|| -> Result<Self, CaptureError> {
            let common =
                pipeline::support::git_dir::git_common_dir_in(repo).map_err(CaptureError)?;
            let receipt = prompt
                .map(|prompt| {
                    pipeline::support::receipt_path::resolve_receipt_path(
                        Some(prompt),
                        None,
                        "preflight.receipt.md",
                    )
                    .map(|path| repo.join(path))
                    .map_err(CaptureError)
                })
                .transpose()?;
            // Only a prompt that exists names a plan scope. Closure is checked first, because
            // a closed worktree must not gain a scope directory.
            let prompt = prompt.filter(|prompt| repo.join(prompt).is_file() || prompt.is_file());
            let plan_scope = prompt
                .map(crate::commands::run_state::plan_input::resolve_scope)
                .transpose()
                .map_err(CaptureError)?;
            if plan_scope.is_some() {
                refuse_closed_worktree(&common, repo, plan_scope.as_deref(), None)?;
            }
            if let (Some(receipt), Some(_)) = (&receipt, &plan_scope) {
                fs::create_dir_all(
                    receipt
                        .parent()
                        .ok_or_else(|| CaptureError("missing pipeline scope".into()))?,
                )?;
            }
            let run = receipt
                .as_ref()
                .map(|receipt| resolve_run(&common, receipt))
                .unwrap_or(RunAssociation::None);
            let coordinator = receipt
                .as_ref()
                .map(|receipt| receipt.with_file_name("coordinator.json"));
            let before = coordinator
                .as_deref()
                .map(coordinator_snapshot)
                .unwrap_or_else(|| json!({"status":"absent"}));
            let operation = begin(
                &common,
                BeginInput {
                    phase: "pipeline-observation".into(),
                    plan_scope: plan_scope.clone(),
                    invocation_id: format!(
                        "{}-{}",
                        std::process::id(),
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    ),
                    run_id: None,
                    worktree: repo.to_path_buf(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: Some(std::process::id()),
                },
            )?
            .operation_id;
            let observation = Self {
                common,
                run,
                operation,
                plan_scope,
                receipt,
                coordinator,
                before,
                worktree: repo.to_path_buf(),
                changes_before: working_tree_changes(repo),
                request,
                invariants: serde_json::Map::new(),
                started: std::time::Instant::now(),
            };
            observation.publish(
                "transition-expected",
                json!({"request":observation.request,"before":observation.before}),
            )?;
            Ok(observation)
        })();
        match result {
            Ok(observation) => Some(observation),
            Err(error) => {
                eprintln!("pipeline evidence capture failed: {error}");
                None
            }
        }
    }

    fn publish(&self, kind: &str, content: Value) -> Result<(), CaptureError> {
        let run = match &self.run {
            RunAssociation::Bound(run) => run.clone(),
            _ => entry_id(&self.operation)?,
        };
        EvidenceStore::open(&self.common)?.publish(&event(
            &run,
            &self.operation,
            &format!("{}-{kind}", self.operation),
            "pipeline",
            kind,
            content,
        ))?;
        Ok(())
    }

    pub(crate) fn invariant(&mut self, id: &str, passed: bool) {
        if self
            .invariants
            .get(id)
            .is_some_and(|result| result["status"] == "fail")
        {
            return;
        }
        self.invariants.insert(
            id.into(),
            json!({"status":if passed { "pass" } else { "fail" }}),
        );
    }

    pub(crate) fn association(&self) -> RunAssociation {
        match &self.run {
            RunAssociation::Bound(run) => RunAssociation::Bound(run.clone()),
            RunAssociation::None => RunAssociation::None,
            RunAssociation::Unknown => RunAssociation::Unknown,
        }
    }

    /// Ends the pipeline operation of this run on a true pipeline termination. `None` records
    /// completion. A stop reason records a stop.
    pub(crate) fn terminate_pipeline(&mut self, stop: Option<&str>) {
        self.refresh_association();
        let result = (|| -> Result<(), CaptureError> {
            let (Some(receipt), RunAssociation::Bound(run)) = (&self.receipt, &self.run) else {
                return Ok(());
            };
            if let Some(operation) = end_pipeline_operation(&self.common, receipt, run, stop)? {
                println!("terminal_operation_id: {operation}");
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("pipeline evidence capture failed: {error}");
        }
    }

    /// Reads the run association again, since a guarded entry can bind the run after the
    /// observation started.
    pub(crate) fn refresh_association(&mut self) {
        let Some(receipt) = self.receipt.as_ref() else {
            return;
        };
        let resolved = resolve_run(&self.common, receipt);
        if !matches!(
            (&self.run, &resolved),
            (RunAssociation::None, RunAssociation::Unknown)
        ) {
            self.run = resolved;
        }
    }

    /// Opens a new pipeline operation before a bound run writes again after a terminal stop. A run
    /// with an open operation, or with no earlier one, is left unchanged.
    pub(crate) fn resume_pipeline_operation(&mut self) -> Result<(), CaptureError> {
        let (RunAssociation::Bound(run), Some(receipt)) = (self.association(), &self.receipt)
        else {
            return Ok(());
        };
        if pipeline_operation(&self.common, receipt, &run)?.is_some()
            || !entries(&EvidenceStore::open(&self.common)?, &run)?
                .iter()
                .any(|record| record.source_kind == "operation-begin" && record.phase == "pipeline")
        {
            return Ok(());
        }
        let worktree = self.worktree.clone();
        let operation = self.pipeline_operation(&run, &worktree, None, None)?;
        println!("operation_id: {operation}");
        Ok(())
    }
    pub(crate) fn pipeline_operation(
        &mut self,
        run: &str,
        repo: &Path,
        host: Option<&str>,
        session: Option<&str>,
    ) -> Result<String, CaptureError> {
        let operation = begin(
            &self.common,
            BeginInput {
                phase: "pipeline".into(),
                plan_scope: self.plan_scope.clone(),
                invocation_id: self.operation.clone(),
                run_id: Some(run.into()),
                worktree: repo.to_path_buf(),
                host: host.unwrap_or("gal").into(),
                host_session: session.map(str::to_owned),
                owner_pid: None,
            },
        )?
        .operation_id;
        let receipt = self
            .receipt
            .as_ref()
            .ok_or_else(|| CaptureError("pipeline scope unavailable".into()))?;
        associate_run(&self.common, receipt, run, &operation)?;
        self.run = RunAssociation::Bound(run.into());
        Ok(operation)
    }

    pub(crate) fn finish(mut self, exit: gal_engine::ExitCode, detail: Value) {
        let result = (|| -> Result<(), CaptureError> {
            if let RunAssociation::Bound(run) = &self.run {
                let store = EvidenceStore::open(&self.common)?;
                let entry = entry_id(&self.operation)?;
                for id in [
                    &self.operation,
                    &format!("{}-transition-expected", self.operation),
                ] {
                    match store.read(&entry, id) {
                        Ok(mut record) => {
                            record.run_id = run.clone();
                            store.publish(&record)?;
                        }
                        Err(StoreError::NotFound(_)) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            let after = self
                .coordinator
                .as_deref()
                .map(coordinator_snapshot)
                .unwrap_or_else(|| json!({"status":"absent"}));
            let coordinated = [&self.before, &after]
                .iter()
                .any(|snapshot| snapshot["state"]["profile"] == "codex_stop_v1");
            for id in [
                "inv-authorization-binding",
                "inv-allowed-edge",
                "inv-completed-evidence",
                "inv-single-custody",
                "inv-terminal-quiescence",
            ] {
                if !coordinated || !self.invariants.contains_key(id) {
                    self.invariants.insert(id.into(), json!({"status":"not-evaluated", "reason":if coordinated { "boundary-check-not-run" } else { "no-coordinator" }}));
                }
            }
            let association = match &self.run {
                RunAssociation::Bound(_) => "bound",
                RunAssociation::None => "no-bound-run",
                RunAssociation::Unknown => "run-association-unknown",
            };
            let required_receipts = self
                .receipt
                .as_ref()
                .map(|receipt| {
                    // The orchestrator checkpoint receipt is not required, because it is
                    // transient: only a guarded run writes one, and consumption removes it.
                    // Archive still includes a present one.
                    vec![
                        receipt.clone(),
                        receipt.with_file_name("pipeline-handback-check.receipt.md"),
                    ]
                })
                .unwrap_or_default();
            self.publish("transition", json!({"request":self.request,"before":self.before["state"],"after":after["state"],
                "before_read":self.before,"after_read":after,"before_revision":self.before["state"]["revision"],"after_revision":after["state"]["revision"],
                "task_cursor":{"before":self.before["state"]["task_id"],"after":after["state"]["task_id"]},
                "required_receipts":required_receipts,
                "allowed_files":self.request.get("allowed_files").cloned().unwrap_or_else(|| json!([])),"actual_change_summary":{"coordinator_changed":self.before != after,"before":self.changes_before,"after":working_tree_changes(&self.worktree)},
                "invariants":self.invariants,"run_association":association,"exit_code":exit as i32,"duration_ms":self.started.elapsed().as_millis(),"detail":detail}))?;
            end(&self.common, &self.operation, "completed", None, None)
        })();
        if let Err(error) = result {
            eprintln!("pipeline evidence capture failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coordinator_file_reads_as_absent_malformed_or_present() {
        let scope = tempfile::tempdir().unwrap();
        let path = scope.path().join("coordinator.json");
        assert_eq!(coordinator_snapshot(&path), json!({"status":"absent"}));

        fs::write(&path, "{").unwrap();
        assert_eq!(coordinator_snapshot(&path)["status"], "malformed");

        fs::write(&path, r#"{"revision":3}"#).unwrap();
        assert_eq!(
            coordinator_snapshot(&path),
            json!({"status":"present", "state":{"revision":3}})
        );
    }
}
