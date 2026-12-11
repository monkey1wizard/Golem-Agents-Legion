use super::*;

/// Refuses work on a run that has a terminal record. A writer calls it while it holds the
/// operation lock.
pub(crate) fn refuse_retired_run(common: &Path, run: &str) -> Result<(), CaptureError> {
    if retired_record(&EvidenceStore::open(common)?, run)?.is_some() {
        return Err(archive_error("Closed: pipeline run is retired"));
    }
    Ok(())
}

/// The run that coordinator or documentation state bytes account to.
pub(super) fn coordinator_run(bytes: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(bytes).ok()?["accounting_run"]["run_id"]
        .as_str()
        .map(str::to_owned)
}

/// Takes the operation lock for a write to the state file of `run` and refuses a retired run.
/// The caller keeps the returned lock until the write ends. A state file that names no run, or
/// that is outside a Git worktree, has no terminal record to check.
pub(crate) fn guard_run_state(
    state: &Path,
    run: Option<&str>,
) -> Result<Option<fs::File>, CaptureError> {
    let recorded = fs::read(state)
        .ok()
        .and_then(|bytes| coordinator_run(&bytes));
    let Some(run) = run.or(recorded.as_deref()) else {
        return Ok(None);
    };
    let state = std::path::absolute(state)?;
    let Some(root) = state
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
    else {
        return Ok(None);
    };
    let common = pipeline::support::git_dir::git_common_dir_in(root).map_err(CaptureError)?;
    let held = lock(&common)?;
    refuse_retired_run(&common, run)?;
    Ok(Some(held))
}

/// Guards one coordinator or documentation state write. The new bytes name the run, so a new run
/// can replace the state of a retired one.
pub(crate) fn guard_state_write(
    state: &Path,
    bytes: &[u8],
) -> Result<Option<fs::File>, CaptureError> {
    if !state
        .file_name()
        .is_some_and(|name| name == "coordinator.json" || name == "documentation-state.json")
    {
        return Ok(None);
    }
    match coordinator_run(bytes) {
        Some(run) => guard_run_state(state, Some(&run)),
        None => Ok(None),
    }
}

/// Writes a state file atomically. A coordinator write holds the operation lock and refuses a
/// retired run.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent"))?;
    fs::create_dir_all(parent)?;
    let _held =
        guard_state_write(path, bytes).map_err(|error| std::io::Error::other(error.to_string()))?;
    pipeline::support::atomic_write::write_atomic(path, bytes)
}

/// Writes documentation state for `run`, which that state usually does not record.
pub(crate) fn write_documentation_state(
    state: &Path,
    bytes: &[u8],
    run: &str,
) -> Result<(), String> {
    // State that records its own run is guarded by the write itself, which takes the same lock.
    let _held = match coordinator_run(bytes) {
        Some(_) => None,
        None => guard_run_state(state, Some(run)).map_err(|error| error.to_string())?,
    };
    atomic_write(state, bytes).map_err(|error| error.to_string())
}

/// Guards a projection journal write of the run that the coordinator beside the journal records.
pub(crate) fn guard_run_journal(journal: &Path) -> Result<Option<fs::File>, String> {
    guard_run_state(&journal.with_file_name("coordinator.json"), None)
        .map_err(|error| error.to_string())
}

/// Recovers a projection journal unless its run is retired.
pub(crate) fn recover_run_journal(journal: &Path) -> Result<(), String> {
    let _held = guard_run_journal(journal)?;
    pipeline::projection_journal::recover(journal)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Saves the immutable terminal record of one run, with its end time and evidence cutoff, and
/// closes the run. A verified goal also stores the handoff that stays after cleanup. A repeated
/// call keeps the first record.
pub(crate) fn record_pipeline_terminal(
    worktree: &Path,
    prompt: &Path,
    run: &str,
    outcome: &str,
) -> Result<Value, CaptureError> {
    let root = worktree.canonicalize()?;
    let common = pipeline::support::git_dir::git_common_dir_in(&root)
        .map_err(CaptureError)?
        .canonicalize()?;
    let scope =
        crate::commands::run_state::plan_input::resolve_scope(prompt).map_err(CaptureError)?;
    let directory = root.join(".dev/pipeline").join(&scope);
    let store = EvidenceStore::open(&common)?;
    let _operation = lock(&common)?;
    let content = match retired_record(&store, run)? {
        Some(record) => {
            if record.content["source_worktree"] != json!(root)
                || record.content["plan_scope"] != json!(scope)
                || record.content["outcome"] != json!(outcome)
            {
                return Err(archive_error("terminal record of this run differs"));
            }
            record.content
        }
        None => {
            if lookup_run_generation(&common, &directory.join("preflight.receipt.md"), run)?
                .is_none()
            {
                return Err(archive_error("run has no association at this scope"));
            }
            let _revision = crate::commands::run_state::custody::EntryLock::acquire(
                directory.join(".coordinator-revision-lock"),
            )
            .map_err(|error| {
                archive_error(format!("coordinator revision lock unavailable: {error}"))
            })?;
            let handoff = (outcome == "goal-verified")
                .then(|| terminal_handoff(&root, &directory, &scope, run))
                .transpose()?;
            let ended = now();
            let content = json!({"run_id":run,"plan_scope":scope,"source_worktree":root,
                "outcome":outcome,"end_unix_ms":ended,"cutoff_unix_ms":ended,"handoff":handoff});
            let operation = format!("op-{}", &digest_bytes(run.as_bytes())[..16]);
            let mut record = event(
                run,
                &operation,
                TERMINAL_EVENT,
                "pipeline",
                TERMINAL_EVENT,
                content,
            );
            record.recorded_at_unix_ms = ended;
            store.publish(&record)?;
            record.content
        }
    };
    write_terminal_marker(&common, &root, run, &scope)?;
    Ok(content)
}

/// The closure marker of one retired run. Its file identity includes the boundary, so it never
/// replaces the marker that a finalize boundary writes for the same run and scope.
pub(super) fn write_terminal_marker(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<(), CaptureError> {
    let marker = archive_root(common).join("closures").join(format!(
        "{}.json",
        digest_bytes(&archive_json(&json!([root, run, scope, TERMINAL_EVENT]))?)
    ));
    check_archive_path(&marker)?;
    if marker.try_exists()? {
        return Ok(());
    }
    if let Some(parent) = marker.parent() {
        fs::create_dir_all(parent)?;
    }
    archive_replace(
        &marker,
        &archive_json(&json!({"source_worktree":root,"run_id":run,"scope":scope,
            "boundary":TERMINAL_EVENT}))?,
    )
}

/// Verifies the coordinator and both receipts of a verified goal on their original bytes, without
/// taking a lock, and returns the minimal handoff with their redacted bytes.
pub(super) fn terminal_handoff(
    root: &Path,
    directory: &Path,
    scope: &str,
    run: &str,
) -> Result<Value, CaptureError> {
    let coordinator_path = directory.join("coordinator.json");
    let coordinator = match fs::read(&coordinator_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let state = coordinator
        .as_deref()
        .map(serde_json::from_slice::<pipeline::coordinator::CoordinatorState>)
        .transpose()
        .map_err(|error| archive_error(format!("coordinator malformed: {error}")))?;
    if state.as_ref().is_some_and(|state| {
        state.plan_scope != scope
            || state
                .accounting_run
                .as_ref()
                .is_some_and(|accounting| accounting.run_id != run)
    }) {
        return Err(archive_error("coordinator scope or run mismatch"));
    }
    let preflight_path = directory.join("preflight.receipt.md");
    let preflight = fs::read(&preflight_path)?;
    let handback_path = directory.join("pipeline-handback-check.receipt.md");
    let handback = fs::read(&handback_path)?;
    let text = |bytes: &[u8]| {
        String::from_utf8(bytes.to_vec()).map_err(|_| archive_error("receipt is not text"))
    };
    let preflight_text = text(&preflight)?;
    let handback_text = text(&handback)?;
    let field = |source: &str, name: &str| {
        receipt_field(source, name)
            .map(|value| value.map(str::to_owned))
            .map_err(CaptureError)
    };
    verified_terminal_envelope(&preflight_text, root, scope, state.as_ref())?;
    let envelope = verified_terminal_envelope(&handback_text, root, scope, state.as_ref())?;
    if field(&preflight_text, "run_id")?.as_deref() != Some(run) {
        return Err(archive_error("preflight receipt run mismatch"));
    }
    if field(&handback_text, "decision")?.as_deref() != Some("goal-verified") {
        return Err(archive_error("handback receipt is not goal-verified"));
    }
    let head = std::process::Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()?;
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    if head.is_empty() || field(&handback_text, "head")?.as_deref() != Some(head.as_str()) {
        return Err(archive_error("handback receipt commit mismatch"));
    }
    let guarded = state.as_ref().is_some_and(|state| {
        state
            .activation_digest
            .as_deref()
            .is_some_and(|digest| !digest.trim().is_empty())
    });
    if guarded && !envelope.binding_scope.starts_with("coordinator:") {
        return Err(archive_error("guarded run needs a coordinator receipt"));
    }
    if envelope.binding_scope.starts_with("coordinator:") {
        let state = state
            .as_ref()
            .ok_or_else(|| archive_error("coordinator unavailable"))?;
        let commit = state
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.commit.as_deref())
            .unwrap_or("none");
        if field(&handback_text, "coordinator_revision")? != Some(state.revision.to_string())
            || field(&handback_text, "coordinator_commit")?.as_deref() != Some(commit)
        {
            return Err(archive_error("handback receipt coordinator mismatch"));
        }
    }
    let sealed = |path: &Path, bytes: &[u8]| -> Result<Value, CaptureError> {
        let source = archived_source(SourceClass::Live, path, bytes)?;
        Ok(
            json!({"path":source.path,"original_sha256":source.original_sha256,
            "original_length":source.original_length,"redacted_sha256":source.archived_sha256,
            "redacted":source.content}),
        )
    };
    Ok(
        json!({"run_id":run,"plan_scope":scope,"source_worktree":root,"head":head,
        "binding_scope":envelope.binding_scope,
        "execution_binding_sha256":envelope.execution_binding_sha256,
        "executable_path":envelope.executable_path,
        "executable_sha256":envelope.executable_sha256,
        "coordinator_revision":state.as_ref().map(|state| state.revision),
        "coordinator":coordinator.as_deref().map(|bytes| sealed(&coordinator_path, bytes)).transpose()?,
        "preflight":sealed(&preflight_path, &preflight)?,
        "handback":sealed(&handback_path, &handback)?}),
    )
}

/// A receipt envelope that agrees with its executable, this worktree, and the coordinator.
pub(super) fn verified_terminal_envelope(
    text: &str,
    root: &Path,
    scope: &str,
    state: Option<&pipeline::coordinator::CoordinatorState>,
) -> Result<pipeline::receipt::ReceiptEnvelope, CaptureError> {
    let envelope = pipeline::receipt::parse_receipt_envelope(text).map_err(CaptureError)?;
    let common = pipeline::support::git_dir::git_common_dir_in(root).ok();
    let executable_sha256 =
        digest_bytes(&crate::commands::pipeline_execution::read_bound_executable(
            Path::new(&envelope.executable_path),
            &envelope.executable_sha256,
            common.as_deref(),
        )?);
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: envelope.binding_scope.clone(),
        worktree_root: crate::commands::pipeline_execution::binding_path_text(root),
        executable_path: envelope.executable_path.clone(),
        executable_sha256,
    };
    if binding.executable_sha256 != envelope.executable_sha256
        || binding
            .digest()
            .map_err(|error| archive_error(error.to_string()))?
            != envelope.execution_binding_sha256
    {
        return Err(archive_error("receipt execution binding mismatch"));
    }
    if envelope.binding_scope.starts_with("coordinator:") {
        let path = root
            .join(".dev/pipeline")
            .join(scope)
            .join("coordinator.json")
            .canonicalize()?
            .to_string_lossy()
            .replace('\\', "/");
        if envelope.binding_scope != format!("coordinator:{scope}")
            || envelope.coordinator_path.as_deref() != Some(path.as_str())
            || state.and_then(|state| state.execution_binding.as_ref()) != Some(&binding)
        {
            return Err(archive_error("receipt coordinator binding mismatch"));
        }
    }
    Ok(envelope)
}

/// What one ordinary preflight leaves in the evidence entry of its observation.
pub(crate) struct EntryNote {
    /// `preflight` or `precondition-refusal`.
    pub kind: &'static str,
    pub prompt_sha256: String,
    /// Root of the bounded repair chain that this attempt continues.
    pub root: Option<String>,
    pub evidence: Value,
}

/// Refuses `root` unless it is an open, unbound refusal chain of this worktree and plan scope.
pub(crate) fn check_entry_parent(
    common: &Path,
    worktree: &Path,
    plan_scope: &str,
    root: &str,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    let _lock = lock(common)?;
    verify_entry_parent(&store, &fs::canonicalize(worktree)?, plan_scope, root)
}

pub(super) fn verify_entry_parent(
    store: &EvidenceStore,
    worktree: &Path,
    plan_scope: &str,
    root: &str,
) -> Result<(), CaptureError> {
    let refuse = |why: &str| Err(CaptureError(format!("entry operation {root} {why}")));
    let Ok(entry) = entry_id(root) else {
        return refuse("is not an operation id");
    };
    let record = match store.read(&entry, &format!("{root}-preflight-entry")) {
        Ok(record) => record,
        Err(StoreError::NotFound(_)) => return refuse("has no recorded preflight entry"),
        Err(error) => return Err(error.into()),
    };
    let content = &record.content;
    if retired_record(store, &entry)?.is_some() {
        return refuse("is closed");
    }
    if !content["root"].is_null() {
        return refuse("is not the root of its chain");
    }
    if content["worktree"].as_str() != Some(worktree.to_string_lossy().as_ref())
        || content["plan_scope"].as_str() != Some(plan_scope)
    {
        return refuse("belongs to another worktree or plan scope");
    }
    match store.read(&entry, "entry-bound") {
        Ok(_) => return refuse("is already bound to a run"),
        Err(StoreError::NotFound(_)) => {}
        Err(error) => return Err(error.into()),
    }
    if !content["run_id"].is_null() {
        return refuse("is already bound to a run");
    }
    if content["outcome"].as_str() != Some("refused") {
        return refuse("is not a refusal");
    }
    Ok(())
}

impl PipelineObservation {
    /// Ends the observation like `finish`, then records the preflight entry and returns its
    /// operation id. A passing attempt of a repair chain links the whole chain to its run.
    pub(crate) fn finish_entry(
        self,
        exit: gal_engine::ExitCode,
        detail: Value,
        note: EntryNote,
    ) -> Result<String, CaptureError> {
        let common = self.common.clone();
        let operation = self.operation.clone();
        let plan_scope = self.plan_scope.clone();
        let worktree = fs::canonicalize(&self.worktree)?;
        let run = match &self.run {
            RunAssociation::Bound(run) => Some(run.clone()),
            _ => None,
        };
        self.finish(exit, detail);
        let store = EvidenceStore::open(&common)?;
        let entry = entry_id(&operation)?;
        // The end record is the last one `finish` writes.
        store.read(&entry, &format!("{operation}-end"))?;
        let _lock = lock(&common)?;
        if let Some(root) = &note.root {
            let scope = plan_scope.as_deref().unwrap_or_default();
            verify_entry_parent(&store, &worktree, scope, root)?;
        }
        let passed = exit == gal_engine::ExitCode::Success;
        store.publish(&event(
            &entry,
            &operation,
            &format!("{operation}-preflight-entry"),
            "pipeline",
            "preflight-entry",
            json!({"kind":note.kind,"outcome":if passed { "pass" } else { "refused" },
                "worktree":worktree.to_string_lossy(),"plan_scope":plan_scope,
                "prompt_sha256":note.prompt_sha256,"root":note.root,"run_id":run,
                "evidence":note.evidence}),
        ))?;
        let Some(root) = note.root else {
            return Ok(operation);
        };
        let parent = entry_id(&root)?;
        let sequence = store.read(&entry, &operation)?.content["sequence"].clone();
        store.publish(&event(
            &parent,
            &operation,
            &format!("{operation}-entry-attempt"),
            "pipeline",
            "entry-attempt",
            json!({"root":root,"attempt":operation,"sequence":sequence}),
        ))?;
        let Some(run) = run.filter(|_| passed) else {
            return Ok(operation);
        };
        let mut attempts: Vec<(u64, String)> = entries(&store, &parent)?
            .into_iter()
            .filter(|record| record.source_kind == "entry-attempt")
            .map(|record| {
                (
                    record.content["sequence"].as_u64().unwrap_or_default(),
                    record.operation_id,
                )
            })
            .collect();
        attempts.sort();
        let members: Vec<&str> = std::iter::once(root.as_str())
            .chain(attempts.iter().map(|(_, attempt)| attempt.as_str()))
            .collect();
        // The run record comes first: a chain marked bound always has its members listed.
        store.publish(&event(
            &run,
            &operation,
            &format!("{root}-entry-chain"),
            "pipeline",
            "entry-chain",
            json!({"root":root,"members":members}),
        ))?;
        store.publish(&event(
            &parent,
            &operation,
            "entry-bound",
            "pipeline",
            "entry-bound",
            json!({"run_id":run}),
        ))?;
        Ok(operation)
    }
}
