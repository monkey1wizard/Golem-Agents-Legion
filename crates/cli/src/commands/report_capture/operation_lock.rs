use super::*;

/// The success handoff that can stand in for the missing file at `path`.
pub(crate) fn archived_handoff_for(path: &Path) -> Result<Option<ArchivedHandoff>, String> {
    archived_handoff_by(path, Rebind::Refuse)
}

/// [`archived_handoff_for`] for the finalize verification path, which accepts a rebind to a newer
/// private generation. See [`read_archived_handoff_for_finalize`].
pub(crate) fn archived_handoff_for_finalize(
    path: &Path,
) -> Result<Option<ArchivedHandoff>, String> {
    archived_handoff_by(path, Rebind::Accept)
}

/// The success handoff that answers for `path` under `policy`. Only `report_capture` chooses a
/// policy. Every other caller names it through [`archived_handoff_for`] or
/// [`archived_handoff_for_finalize`].
pub(super) fn archived_handoff_by(
    path: &Path,
    policy: Rebind,
) -> Result<Option<ArchivedHandoff>, String> {
    let Some((root, scope, _)) = split_scope_path(path) else {
        return Ok(None);
    };
    match policy {
        Rebind::Refuse => read_archived_handoff(&root, &scope),
        Rebind::Accept => read_archived_handoff_for_finalize(&root, &scope),
    }
    .map_err(|error| error.to_string())
}

/// Reads a file of a run scope, classifying newer-generation archive refusal as `Superseded`.
pub(crate) fn read_scope_file_classified(path: &Path) -> Result<Option<Vec<u8>>, ScopeFileError> {
    match fs::read(path) {
        Ok(bytes) => return Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(ScopeFileError::Other(error.to_string())),
    }
    let Some((root, scope, name)) = split_scope_path(path) else {
        return Ok(None);
    };
    let handoff =
        read_archived_handoff_typed(&root, &scope, Rebind::Refuse).map_err(
            |error| match error {
                ArchivedHandoffError::Superseded => {
                    ScopeFileError::Superseded(SUPERSEDED_GENERATION_MESSAGE.to_owned())
                }
                ArchivedHandoffError::Capture(error) => ScopeFileError::Other(error.to_string()),
            },
        )?;
    Ok(handoff.and_then(|mut handoff| handoff.files.remove(&name)))
}

/// Reads a file of a run scope. A live file always wins. A missing file is answered only by a
/// verified success handoff and its ZIP; `None` means that neither holds it.
pub(crate) fn read_scope_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    read_scope_file_classified(path).map_err(ScopeFileError::into_message)
}

pub(super) fn lock_with_timeout(
    common_dir: &Path,
    timeout: Duration,
) -> Result<fs::File, CaptureError> {
    let path = common_dir.join("gal/evidence/v1/.operation-lock");
    match wait_for_file_lock(&path, timeout, |line| eprintln!("{line}"))? {
        LockWait::Held(file) => Ok(file),
        LockWait::TimedOut(detail) => {
            Err(CaptureError(format!("operation lock timeout: {detail}")))
        }
    }
}

pub(super) fn lock(common_dir: &Path) -> Result<fs::File, CaptureError> {
    lock_with_timeout(common_dir, LOCK_TIMEOUT)
}
pub(super) fn ownership(record: &EvidenceRecord) -> AttemptOwnership {
    let Some(pid) = record.content["owner_pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
    else {
        return AttemptOwnership::Unknown;
    };
    match dispatch::dispatch::process_ownership(pid, record.content["owner_birth"].as_str()) {
        dispatch::dispatch::ProcessOwnership::Live => AttemptOwnership::Live,
        dispatch::dispatch::ProcessOwnership::Dead => AttemptOwnership::Dead,
        dispatch::dispatch::ProcessOwnership::Unknown => AttemptOwnership::Unknown,
    }
}
/// Records an unfinished operation as interrupted when the process that owns it has ended.
/// `true` means that the record was written. An operation without a recorded owner, or with
/// an owner that may still run, stays open.
pub(super) fn interrupt_dead_owner(
    store: &EvidenceStore,
    entry: &str,
    begin: &EvidenceRecord,
) -> Result<bool, CaptureError> {
    if ownership(begin) != AttemptOwnership::Dead {
        return Ok(false);
    }
    store.publish(&event(
        entry,
        &begin.operation_id,
        &format!("{}-interrupted", begin.operation_id),
        &begin.phase,
        "operation-interrupted",
        json!({"status":"interrupted","ownership":"dead"}),
    ))?;
    Ok(true)
}
pub(super) fn inspect_unfinished(
    store: &EvidenceStore,
    common_dir: &Path,
) -> Result<u64, CaptureError> {
    let mut sequence = 0;
    for entry in fs::read_dir(common_dir.join("gal/evidence/v1"))? {
        let entry = entry?;
        let run = entry.file_name().to_string_lossy().into_owned();
        if !run.starts_with("entry-") || !entry.file_type()?.is_dir() {
            continue;
        }
        let records = entries(store, &run)?;
        for begin in records
            .iter()
            .filter(|r| r.source_kind == "operation-begin")
        {
            sequence = sequence.max(begin.content["sequence"].as_u64().unwrap_or(0));
            let end = format!("{}-end", begin.operation_id);
            let interrupted = format!("{}-interrupted", begin.operation_id);
            if records
                .iter()
                .any(|r| r.event_id == end || r.event_id == interrupted)
            {
                continue;
            }
            interrupt_dead_owner(store, &run, begin)?;
        }
    }
    Ok(sequence)
}
pub(super) fn binding(input: &BeginInput) -> Value {
    let reason = if input.host_session.is_none() {
        Some("session-absent")
    } else {
        match dispatch::host_session::HostKind::parse(&input.host) {
            None
            | Some(
                dispatch::host_session::HostKind::OpenCode
                | dispatch::host_session::HostKind::Copilot
                | dispatch::host_session::HostKind::Agy,
            ) => Some("host-unsupported"),
            Some(
                dispatch::host_session::HostKind::Claude | dispatch::host_session::HostKind::Codex,
            ) => match bind_orchestrator(
                Some(&input.host),
                input.host_session.as_deref(),
                &input.worktree,
                "",
                0,
            ) {
                OrchestratorRecord::Bound(_) => None,
                _ => Some("session-mismatch"),
            },
        }
    };
    match reason {
        Some(reason) => json!({"status":"unavailable", "reason":reason}),
        None => json!({"status":"verified", "reason":null}),
    }
}
pub(super) fn marker(input: &BeginInput, message: &str) {
    let dir = input.worktree.join(".dev/pipeline/usage-gap");
    if fs::create_dir_all(&dir).is_ok() {
        let key = digest_bytes(input.invocation_id.as_bytes());
        let _ = fs::write(
            dir.join(format!("{}.json", &key[..16])),
            json!({"phase":input.phase,"invocation_id":input.invocation_id,"reason":message})
                .to_string(),
        );
    }
}
pub(super) fn import_markers(
    store: &EvidenceStore,
    run: &str,
    op: &str,
    input: &BeginInput,
    operation_begin: &Value,
) -> Result<Vec<PathBuf>, CaptureError> {
    // Only markers written by an invocation of this operation are imported and removed: the
    // current one, or the one in `operation_begin`. Other markers stay and are returned as gaps.
    let mut gaps = Vec::new();
    for (path, bytes, content) in gap_markers(&input.worktree)? {
        let owned = content["invocation_id"].as_str().is_some_and(|id| {
            id == input.invocation_id || operation_begin["invocation_id"].as_str() == Some(id)
        });
        if !owned {
            gaps.push(path);
            continue;
        }
        let id = format!("gap-{}", &digest_bytes(&bytes)[..16]);
        let record = event(run, op, &id, &input.phase, "capture-gap", content);
        match store.read(run, &id) {
            Ok(_) => {}
            Err(StoreError::NotFound(_)) => {
                store.publish(&record)?;
            }
            Err(e) => return Err(e.into()),
        };
        fs::remove_file(path)?;
    }
    Ok(gaps)
}

/// The usage-gap markers of one worktree in path order, each with its original bytes and parsed
/// content. A body that is not JSON parses as null, so no invocation can claim it.
pub(super) fn gap_markers(worktree: &Path) -> Result<Vec<(PathBuf, Vec<u8>, Value)>, CaptureError> {
    let files = match fs::read_dir(worktree.join(".dev/pipeline/usage-gap")) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut markers = Vec::new();
    for file in files {
        let path = file?.path();
        if !path.is_file() {
            continue;
        }
        let bytes = fs::read(&path)?;
        let content = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        markers.push((path, bytes, content));
    }
    markers.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(markers)
}

pub(crate) fn begin(common_dir: &Path, input: BeginInput) -> Result<BeginOutcome, CaptureError> {
    let result = begin_inner(common_dir, &input);
    if let Err(e) = &result {
        if !e.0.starts_with("Closed:") {
            marker(&input, &e.0);
        }
    }
    result
}
pub(super) fn begin_inner(
    common_dir: &Path,
    input: &BeginInput,
) -> Result<BeginOutcome, CaptureError> {
    let store = EvidenceStore::open(common_dir)?;
    let _lock = lock(common_dir)?;
    let mut closure_run = input.run_id.as_deref();
    if let Some(run) = closure_run.filter(|_| input.phase == "finalize") {
        if retired_record(&store, run)?.is_some() {
            admit_retired_finalize(common_dir, input, run).map_err(|error| {
                archive_error(format!("Closed: pipeline run is retired: {error}"))
            })?;
            // The run's own terminal closure does not cover its admitted finalize accounting.
            closure_run = None;
        }
    }
    refuse_closed_worktree(
        common_dir,
        &input.worktree,
        input.plan_scope.as_deref(),
        closure_run,
    )?;
    let sequence = inspect_unfinished(&store, common_dir)?
        .checked_add(1)
        .ok_or_else(|| CaptureError("operation sequence exhausted".into()))?;
    if let Some(run) = input
        .run_id
        .as_ref()
        .filter(|_| matches!(input.phase.as_str(), "pipeline" | "finalize"))
    {
        for directory in fs::read_dir(common_dir.join("gal/evidence/v1"))? {
            let directory = directory?;
            let entry = directory.file_name().to_string_lossy().into_owned();
            if !entry.starts_with("entry-") || !directory.file_type()?.is_dir() {
                continue;
            }
            for record in entries(&store, &entry)? {
                if record.source_kind != "operation-begin"
                    || record.phase != input.phase
                    || record.content["run_id"].as_str() != Some(run)
                {
                    continue;
                }
                match store.read(&entry, &format!("{}-end", record.operation_id)) {
                    Ok(_) => continue,
                    Err(StoreError::NotFound(_)) => {}
                    Err(e) => return Err(e.into()),
                }
                let mut linked = record.clone();
                linked.run_id = run.clone();
                linked.event_id = format!("{}-{}", input.phase, record.operation_id);
                store.publish(&linked)?;
                import_markers(&store, &entry, &record.operation_id, input, &record.content)?;
                return Ok(BeginOutcome {
                    operation_id: record.operation_id,
                    binding: record.content["binding"].clone(),
                });
            }
        }
        for record in entries(&store, run)? {
            if record.source_kind == "operation-begin" && record.phase == input.phase {
                let entry = entry_id(&record.operation_id)?;
                match store.read(&entry, &format!("{}-end", record.operation_id)) {
                    Ok(_) => {}
                    Err(StoreError::NotFound(_)) => {
                        import_markers(
                            &store,
                            &entry,
                            &record.operation_id,
                            input,
                            &record.content,
                        )?;
                        return Ok(BeginOutcome {
                            operation_id: record.operation_id,
                            binding: record.content["binding"].clone(),
                        });
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
    let tuple = json!([
        1,
        input.phase,
        input.worktree.to_string_lossy(),
        input.host,
        input.host_session,
        input.invocation_id
    ]);
    let digest =
        digest_bytes(&serde_json::to_vec(&tuple).map_err(|e| CaptureError(e.to_string()))?);
    let op = format!("op-{}", &digest[..16]);
    let entry = entry_id(&op)?;
    match store.read(&entry, &op) {
        Ok(record) => {
            if let Some(run) = &input.run_id {
                let mut linked = record.clone();
                linked.run_id = run.clone();
                linked.event_id = format!("{}-{op}", input.phase);
                store.publish(&linked)?;
            }
            import_markers(&store, &entry, &op, input, &record.content)?;
            return Ok(BeginOutcome {
                operation_id: op,
                binding: record.content["binding"].clone(),
            });
        }
        Err(StoreError::NotFound(_)) => {}
        Err(e) => return Err(e.into()),
    }
    let binding = binding(input);
    let roster = read_design_roster_version(&input.worktree)?;
    let content = json!({"phase":input.phase,"invocation_id":input.invocation_id,"worktree":input.worktree,"host":input.host,"host_session":input.host_session,"binding":binding,"run_id":input.run_id,"owner_pid":input.owner_pid,"owner_birth":input.owner_pid.and_then(dispatch::dispatch::process_birth_identity),"sequence":sequence,"design_roster_version":roster.design_roster_version,"design_roster_reason":roster.reason});
    let record = event(&entry, &op, &op, &input.phase, "operation-begin", content);
    store.publish(&record)?;
    if let Some(run) = &input.run_id {
        let mut linked = record.clone();
        linked.run_id = run.clone();
        linked.event_id = format!("{}-{op}", input.phase);
        store.publish(&linked)?;
    }
    import_markers(&store, &entry, &op, input, &record.content)?;
    Ok(BeginOutcome {
        operation_id: op,
        binding,
    })
}

pub(crate) struct ArchiveRequest {
    pub target: Option<PathBuf>,
    pub run: String,
    pub worktree: PathBuf,
    pub boundary: String,
    pub proof: Option<String>,
    pub source_set: Option<String>,
    pub prior_proof: Option<String>,
}
