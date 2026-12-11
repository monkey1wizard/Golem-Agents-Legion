use super::*;

/// Refuses work that a closure marker covers. A `pipeline-clean` marker closes its own plan scope,
/// so another scope and a call without a scope pass. A `pipeline-terminal` marker closes only its
/// own run, so other runs and a call without a run pass. Every other marker, including one whose
/// boundary cannot be proven, closes the whole source worktree.
pub(crate) fn refuse_closed_worktree(
    common: &Path,
    worktree: &Path,
    plan_scope: Option<&str>,
    run: Option<&str>,
) -> Result<(), CaptureError> {
    // The terminal record exists before its marker, so it also covers an interrupted closure.
    if let Some(run) = run {
        refuse_retired_run(common, run)?;
    }
    let root = worktree.canonicalize()?;
    let common = common.canonicalize()?;
    let directory = archive_root(&common).join("closures");
    check_archive_path(&directory)?;
    let files = match fs::read_dir(directory) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for file in files {
        let path = file?.path();
        check_archive_path(&path)?;
        let bytes = fs::read(&path)?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|error| archive_error(error.to_string()))?;
        if value["source_worktree"] != json!(root) {
            continue;
        }
        let boundary = match value.get("boundary") {
            Some(boundary) => boundary.as_str().map(str::to_owned),
            None => proven_closure_boundary(&common, &path, &bytes, &value),
        };
        let archived = value["scope"].as_str().filter(|scope| !scope.is_empty());
        let outside = boundary.as_deref() == Some("pipeline-clean")
            && archived.is_some_and(|archived| plan_scope != Some(archived))
            || boundary.as_deref() == Some(TERMINAL_EVENT)
                && value["run_id"]
                    .as_str()
                    .is_some_and(|retired| run != Some(retired));
        if !outside {
            return Err(archive_error("Closed: source worktree is archived"));
        }
    }
    Ok(())
}

pub(super) fn archive_context(
    request: &ArchiveRequest,
) -> Result<(PathBuf, PathBuf), CaptureError> {
    correction_store_id(&json!(request.run))?;
    check_archive_path(&request.worktree)?;
    let root = request.worktree.canonicalize()?;
    let top = std::process::Command::new("git")
        .current_dir(&root)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !top.status.success()
        || PathBuf::from(String::from_utf8_lossy(&top.stdout).trim()).canonicalize()? != root
    {
        return Err(archive_error("source worktree must be a Git worktree root"));
    }
    let common = pipeline::support::git_dir::git_common_dir_in(&root)
        .map_err(archive_error)?
        .canonicalize()?;
    let caller = std::env::current_dir()?;
    if pipeline::support::git_dir::git_common_dir_in(&caller)
        .map_err(archive_error)?
        .canonicalize()?
        != common
    {
        return Err(archive_error(
            "source worktree belongs to a different repository",
        ));
    }
    check_archive_path(&archive_root(&common))?;
    Ok((common, root))
}

pub(super) fn archive_files(
    path: &Path,
    files: &mut BTreeSet<PathBuf>,
    skip_store_locks: bool,
    auxiliary_scope: Option<&Path>,
) -> Result<(), CaptureError> {
    // Classify before any directory test, so a link is never entered.
    if let Some(scope) = auxiliary_scope {
        if fs::symlink_metadata(path).is_ok_and(|metadata| linked_metadata(&metadata)) {
            check_auxiliary_link(scope, path)?;
            read_link_node(path)?;
            files.insert(path.to_path_buf());
            return Ok(());
        }
    }
    check_archive_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            files.insert(path.to_path_buf());
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    if metadata.is_dir() {
        for file in fs::read_dir(path)? {
            let file = file?;
            if !skip_store_locks || file.file_name() != ".lock" {
                archive_files(&file.path(), files, skip_store_locks, auxiliary_scope)?;
            }
        }
    } else if metadata.is_file() {
        files.insert(path.to_path_buf());
    } else {
        return Err(archive_error(format!(
            "unsupported archive source: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Paths that a terminated host attempt manifest may name although the file is gone or replaced.
pub(super) struct CleanedHostArtifacts {
    pub(super) snapshot: PathBuf,
    pub(super) spec: PathBuf,
    /// An abandoned finalize review attempt never wrote its receipt.
    pub(super) may_lack_receipt: bool,
}

pub(super) fn cleaned_host_artifacts(
    path: &Path,
    bytes: &[u8],
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<Option<CleanedHostArtifacts>, CaptureError> {
    use dispatch::host_attempt_state::{HostAttemptState, HostTerminalState};

    let scope_dir = root.join(".dev/pipeline").join(scope);
    let Some(parts) = path.strip_prefix(&scope_dir).ok().map(Path::components) else {
        return Ok(None);
    };
    let parts: Vec<_> = parts.map(|part| part.as_os_str()).collect();
    let [task, attempts, filename] = parts.as_slice() else {
        return Ok(None);
    };
    let Some(attempt) = filename
        .to_str()
        .and_then(|name| name.strip_suffix(".json"))
    else {
        return Ok(None);
    };
    if *attempts != "host-attempts" {
        return Ok(None);
    }

    let state = HostAttemptState::decode_immutable(bytes)
        .map_err(|error| archive_error(format!("invalid host attempt manifest: {error}")))?;
    let task_dir = scope_dir.join(task);
    let attempt_dir = task_dir.join(attempts);
    check_archive_path(&state.worktree)?;
    check_archive_path(&state.prompt)?;
    // A finalize review attempt names finalize-review as both task and phase.
    let review = [state.task.as_str(), state.phase.as_str()].map(|name| name == "finalize-review");
    let accepted_phase = match review {
        [true, true] => true,
        [false, false] => matches!(state.phase.as_str(), "implement" | "test" | "audit"),
        _ => false,
    };
    if state.attempt_id != attempt
        || state.task.as_str() != *task
        || state.run_id != run
        || state.mode != "host-subagent"
        || !accepted_phase
        || state.worktree.canonicalize()? != root
        || state.prompt.canonicalize()?
            != root.join(".dev/plans").join(format!("{scope}.prompt.md"))
    {
        return Err(archive_error("host attempt archive identity mismatch"));
    }

    let spec = attempt_dir.join(format!("{attempt}.spec.md"));
    let snapshot = task_dir.join(format!("{}-{}.prompt.bak", state.task, state.phase));
    let log = attempt_dir.join(format!("{attempt}.log.md"));
    for (actual, expected) in [
        (&state.spec_path, &spec),
        (&state.snapshot_path, &snapshot),
        (&state.log_path, &log),
    ] {
        check_archive_path(actual)?;
        if !actual.is_absolute()
            || actual.file_name() != expected.file_name()
            || actual.parent().map(Path::canonicalize).transpose()?
                != expected.parent().map(Path::to_path_buf)
        {
            return Err(archive_error("host attempt archive artifact path mismatch"));
        }
    }

    let claim = path.with_extension("close-claim");
    check_archive_path(&claim)?;
    if claim.try_exists()? {
        return Err(archive_error("host attempt still holds a close claim"));
    }
    let log_text = fs::read_to_string(log)?;
    let mut lines = log_text.lines();
    if lines.next() != Some("GAL-DISPATCH-LOG v1") {
        return Err(archive_error("invalid host attempt archive log"));
    }
    let mut header = BTreeMap::new();
    let mut header_ended = false;
    for line in lines {
        if line == "---STDOUT---" {
            header_ended = true;
            break;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| archive_error("invalid host attempt archive log header"))?;
        if header.insert(key, value.trim()).is_some() {
            return Err(archive_error("duplicate host attempt archive log field"));
        }
    }
    for (key, expected) in [
        ("attempt_id", state.attempt_id.as_str()),
        ("executor", "host-subagent"),
        ("host", state.host.as_str()),
        ("task_id", state.task.as_str()),
        ("phase", state.phase.as_str()),
        ("timestamp_start", state.started_at.as_str()),
    ] {
        if header.get(key).copied() != Some(expected) {
            return Err(archive_error("host attempt archive log identity mismatch"));
        }
    }

    if !header_ended {
        return Err(archive_error(
            "unterminated host attempt archive log header",
        ));
    }
    let terminal = header
        .get("terminal_state")
        .and_then(|state| HostTerminalState::parse(state));
    let terminated = matches!(
        terminal,
        Some(HostTerminalState::Completed | HostTerminalState::Abandoned)
    );
    if review == [true, true] && !terminated {
        return Err(archive_error(
            "finalize review host attempt is not terminated",
        ));
    }
    Ok(terminated.then_some(CleanedHostArtifacts {
        snapshot,
        spec,
        may_lack_receipt: review == [true, true] && terminal == Some(HostTerminalState::Abandoned),
    }))
}

/// Whether `path` is the captured stdout or stderr of a process of a test run, a `stdout.log` or
/// `stderr.log` under the `stages` or `units` folder of a `test-runs` folder. Such a file holds
/// process output, which can name paths that no longer exist, so it registers no pointer.
pub(super) fn captured_process_output(path: &Path) -> bool {
    let named = path
        .file_name()
        .is_some_and(|name| name == "stdout.log" || name == "stderr.log");
    let mut in_test_runs = false;
    let mut captured = false;
    for component in path.components() {
        let component = component.as_os_str();
        if in_test_runs && (component == "stages" || component == "units") {
            captured = true;
        }
        in_test_runs |= component == "test-runs";
    }
    named && captured
}

pub(super) fn registered_archive_paths(
    value: &Value,
    root: &Path,
    files: &mut BTreeSet<PathBuf>,
    historical: &mut HistoricalSources,
    removed: &mut RemovedSources<'_>,
    cleaned: Option<&CleanedHostArtifacts>,
) -> Result<(), CaptureError> {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if matches!(
                    key.as_str(),
                    "receipt_path"
                        | "spec_path"
                        | "stdout_path"
                        | "stderr_path"
                        | "output_path"
                        | "manifest_path"
                        | "task_spec_path"
                        | "source_path"
                        | "log_path"
                        | "log_ptr"
                        | "snapshot_path"
                        | "binding_path"
                ) {
                    if let Some(path) = value.as_str().filter(|path| !path.is_empty()) {
                        let path = removed.locate(root, path);
                        let recorded = key
                            .strip_suffix("_path")
                            .and_then(|key| fields.get(&format!("{key}_sha256")))
                            .and_then(Value::as_str);
                        if removed.refer(&path, recorded)? {
                            continue;
                        }
                        check_archive_path(&path)?;
                        let embedded_receipt = key == "receipt_path"
                            && fields
                                .get("receipt_text")
                                .and_then(Value::as_str)
                                .is_some_and(|text| {
                                    fields.get("receipt_sha256").and_then(Value::as_str)
                                        == Some(digest_bytes(text.as_bytes()).as_str())
                                });
                        // Only this manifest's own receipt pointer reaches here with `cleaned`.
                        if key == "receipt_path"
                            && cleaned.is_some_and(|cleaned| cleaned.may_lack_receipt)
                            && fs::symlink_metadata(&path)
                                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        {
                            continue;
                        }
                        let cleaned_path = match (key.as_str(), cleaned) {
                            ("snapshot_path", Some(cleaned)) => Some(&cleaned.snapshot),
                            ("spec_path", Some(cleaned)) => Some(&cleaned.spec),
                            _ => None,
                        };
                        if let Some(cleaned_path) = cleaned_path {
                            match fs::symlink_metadata(&path) {
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    files.insert(cleaned_path.clone());
                                    continue;
                                }
                                Err(error) => return Err(error.into()),
                                // A later attempt of the same task and phase overwrites the
                                // shared snapshot. Its current bytes are archived as a live
                                // source, and the manifest keeps the earlier digest.
                                Ok(metadata) => {
                                    if key == "snapshot_path"
                                        && metadata.is_file()
                                        && recorded.is_some_and(|expected| {
                                            fs::read(&path)
                                                .is_ok_and(|bytes| digest_bytes(&bytes) != expected)
                                        })
                                    {
                                        files.insert(path.canonicalize()?);
                                        continue;
                                    }
                                }
                            }
                        }
                        if !path.is_file() && !embedded_receipt {
                            return Err(archive_error(format!(
                                "uncovered registered source: {}",
                                path.display()
                            )));
                        }
                        let hash_key = key.strip_suffix("_path").map(|key| format!("{key}_sha256"));
                        if let Some(expected) = hash_key
                            .as_ref()
                            .and_then(|key| fields.get(key))
                            .and_then(Value::as_str)
                        {
                            if !embedded_receipt && digest_bytes(&fs::read(&path)?) != expected {
                                return Err(archive_error(format!(
                                    "registered source digest mismatch: {}",
                                    path.display()
                                )));
                            }
                        }
                        let path = if path.exists() {
                            path.canonicalize()?
                        } else {
                            path
                        };
                        if embedded_receipt {
                            if let Some(text) = fields.get("receipt_text").and_then(Value::as_str) {
                                historical.insert(
                                    (path.clone(), digest_bytes(text.as_bytes())),
                                    text.as_bytes().to_vec(),
                                );
                            }
                        }
                        files.insert(path);
                    }
                } else if matches!(key.as_str(), "required_receipts" | "registered_sources") {
                    if let Some(paths) = value.as_array() {
                        for path in paths {
                            if let Some(path) = path.as_str() {
                                let path = removed.locate(root, path);
                                check_archive_path(&path)?;
                                // Older transition records require the transient checkpoint
                                // receipt. Only that file, listed there and absent, is skipped.
                                if key == "required_receipts"
                                    && path.file_name()
                                        == Some("orchestrator-receipt.json".as_ref())
                                    && fs::symlink_metadata(&path).is_err_and(|error| {
                                        error.kind() == std::io::ErrorKind::NotFound
                                    })
                                {
                                    continue;
                                }
                                if removed.refer(&path, None)? {
                                    continue;
                                }
                                if !path.is_file() {
                                    return Err(archive_error(format!(
                                        "uncovered registered source: {}",
                                        path.display()
                                    )));
                                }
                                files.insert(path.canonicalize()?);
                            }
                        }
                    }
                }
                registered_archive_paths(value, root, files, historical, removed, None)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                registered_archive_paths(value, root, files, historical, removed, None)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Which scope the receipts of an operation without a run name. `Some(true)` names this scope,
/// `Some(false)` only another one, and `None` records no receipt.
pub(super) fn unbound_operation_receipt_claim(
    records: &[EvidenceRecord],
    operation_id: &str,
    root: &Path,
    scope: &str,
) -> Option<bool> {
    let pipeline_root = root.join(dispatch::dispatch::PIPELINE_ROOT);
    let mut claim = None;
    for record in records.iter().filter(|record| {
        record.operation_id == operation_id
            && matches!(
                record.source_kind.as_str(),
                "gate-result" | "verification-expected"
            )
    }) {
        let Some(path) = record.content["receipt_path"].as_str() else {
            continue;
        };
        let path = Path::new(path);
        if path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            continue;
        }
        let path = root.join(path);
        let Some(base) = path.ancestors().find(|ancestor| {
            ancestor.ends_with(dispatch::dispatch::PIPELINE_ROOT)
                && ancestor.canonicalize().ok().as_deref() == Some(&pipeline_root)
        }) else {
            continue;
        };
        let Ok(relative) = path.strip_prefix(base) else {
            continue;
        };
        let mut components = relative.components();
        if let (Some(std::path::Component::Normal(receipt_scope)), Some(_)) =
            (components.next(), components.next())
        {
            if receipt_scope == scope {
                return Some(true);
            }
            claim = Some(false);
        }
    }
    claim
}

pub(super) fn archive_evidence_entries(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut selected = BTreeSet::from([
        run.to_owned(),
        scope_entry(
            &root
                .join(".dev/pipeline")
                .join(scope)
                .join("preflight.receipt.md"),
        ),
    ]);
    for record in entries(&store, run)? {
        if let Ok(entry) = entry_id(&record.operation_id) {
            selected.insert(entry);
        }
    }
    for directory in fs::read_dir(common.join("gal/evidence/v1"))? {
        let directory = directory?;
        let name = directory.file_name().to_string_lossy().into_owned();
        if !name.starts_with("entry-") || !directory.file_type()?.is_dir() {
            continue;
        }
        check_archive_path(&directory.path())?;
        let records = entries(&store, &name)?;
        for record in &records {
            if record.source_kind != "operation-begin" {
                continue;
            }
            // Only a receipt inside this scope attributes an operation that names no run.
            if record.content["run_id"].as_str() == Some(run)
                || (unbound_in_worktree(record, root)
                    && unbound_operation_receipt_claim(&records, &record.operation_id, root, scope)
                        == Some(true))
            {
                selected.insert(name.clone());
            }
        }
    }
    Ok(selected)
}

pub(super) fn unbound_in_worktree(record: &EvidenceRecord, root: &Path) -> bool {
    record.content["run_id"].is_null()
        && record.content["worktree"]
            .as_str()
            .is_some_and(|path| Path::new(path).canonicalize().ok().as_deref() == Some(root))
}

/// Operations of this worktree that name no run and no other scope. Archive does not include their
/// evidence, but their writers must still have stopped.
pub(super) fn unclaimed_writer_entries(
    common: &Path,
    root: &Path,
    scope: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut unclaimed = BTreeSet::new();
    let directories = match fs::read_dir(common.join("gal/evidence/v1")) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(unclaimed),
        Err(error) => return Err(error.into()),
    };
    for directory in directories {
        let directory = directory?;
        let name = directory.file_name().to_string_lossy().into_owned();
        if !name.starts_with("entry-") || !directory.file_type()?.is_dir() {
            continue;
        }
        check_archive_path(&directory.path())?;
        let records = entries(&store, &name)?;
        if records.iter().any(|record| {
            record.source_kind == "operation-begin"
                && unbound_in_worktree(record, root)
                && unbound_operation_receipt_claim(&records, &record.operation_id, root, scope)
                    != Some(false)
        }) {
            unclaimed.insert(name);
        }
    }
    Ok(unclaimed)
}

pub(super) fn archive_writers_stopped(
    common: &Path,
    selected: &BTreeSet<String>,
    root: &Path,
    scope: &str,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut writers = unclaimed_writer_entries(common, root, scope)?;
    writers.extend(selected.iter().cloned());
    for entry in &writers {
        let records = entries(&store, entry)?;
        for record in records
            .iter()
            .filter(|record| record.source_kind == "operation-begin")
        {
            if records.iter().any(|other| {
                other.operation_id == record.operation_id
                    && matches!(
                        other.source_kind.as_str(),
                        "operation-end" | "operation-interrupted"
                    )
            }) {
                continue;
            }
            let operation_entry = entry_id(&record.operation_id)?;
            if store
                .read(&operation_entry, &format!("{}-end", record.operation_id))
                .is_ok()
                || store
                    .read(
                        &operation_entry,
                        &format!("{}-interrupted", record.operation_id),
                    )
                    .is_ok()
            {
                continue;
            }
            // An operation whose owner process has ended can never end itself, so it is
            // recorded as interrupted here and does not refuse the archive.
            if interrupt_dead_owner(&store, &operation_entry, record)? {
                continue;
            }
            return Err(archive_error(format!(
                "active writer: {}",
                record.operation_id
            )));
        }
    }
    let leases = root
        .join(dispatch::dispatch::LEASE_ROOT)
        .join("prompt-writers");
    check_archive_path(&leases)?;
    if leases.exists() {
        for file in fs::read_dir(leases)? {
            let path = file?.path();
            check_archive_path(&path)?;
            let text = fs::read_to_string(path)?;
            for line in text.lines().filter_map(|line| line.strip_prefix("prompt=")) {
                let prompt = Path::new(line);
                if crate::commands::run_state::plan_input::resolve_scope(prompt)
                    .ok()
                    .as_deref()
                    == Some(scope)
                {
                    return Err(archive_error("active prompt writer lease"));
                }
            }
        }
    }
    let coordinator = root
        .join(".dev/pipeline")
        .join(scope)
        .join("coordinator.json");
    if coordinator.exists() {
        check_archive_path(&coordinator)?;
        let state: Value = serde_json::from_slice(&fs::read(coordinator)?)
            .map_err(|error| archive_error(error.to_string()))?;
        if state
            .get("active_attempt")
            .is_some_and(|value| !value.is_null())
            || state
                .get("active_attempt_id")
                .is_some_and(|value| !value.is_null())
        {
            return Err(archive_error("active coordinator writer"));
        }
    }
    Ok(())
}

/// Removes the executable copies that the terminal archive of `run` left out. A file goes only
/// when the saved selection of the run lists its path and its bytes still have the listed digest
/// and length. Anything else stays and refuses as a non-text source. The bytes are held nowhere,
/// so each file is named on standard error.
fn drop_left_out_executables(
    common: &Path,
    run: &str,
    files: &mut BTreeSet<PathBuf>,
) -> Result<(), CaptureError> {
    // The evidence scope of a run archive is the run id.
    let Some(selection) = saved_selection(common, run)? else {
        return Ok(());
    };
    if selection["identity"]["id"].as_str() != Some(run) {
        return Ok(());
    }
    for entry in selection["left_out_executables"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let (Some(listed), Some(sha256), Some(length)) = (
            entry["path"].as_str(),
            entry["sha256"].as_str(),
            entry["length"].as_u64(),
        ) else {
            continue;
        };
        let listed = comparable_path(Path::new(listed));
        let Some(path) = files
            .iter()
            .find(|path| comparable_path(path) == listed)
            .cloned()
        else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if digest_bytes(&bytes) == sha256 && bytes.len() as u64 == length {
            eprintln!(
                "archive: left-out executable copy {} sha256={sha256}",
                path.display()
            );
            files.remove(&path);
        }
    }
    Ok(())
}

pub(super) fn archive_primary_files(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    selected: &BTreeSet<String>,
) -> Result<BTreeSet<PathBuf>, CaptureError> {
    let mut files = BTreeSet::new();
    for path in [
        format!(".dev/plans/{scope}.md"),
        format!(".dev/plans/{scope}.prompt.md"),
        ".dev/mistake-register.md".into(),
        ".dev/pipeline/usage-gap".into(),
    ] {
        archive_files(&root.join(path), &mut files, false, None)?;
    }
    let runtime = root.join(".dev/pipeline").join(scope);
    archive_files(&runtime, &mut files, false, Some(&runtime))?;
    drop_left_out_executables(common, run, &mut files)?;
    archive_files(
        &common.join("gal/usage/v1").join(run),
        &mut files,
        true,
        None,
    )?;
    for entry in selected {
        archive_files(
            &common.join("gal/evidence/v1").join(entry),
            &mut files,
            true,
            None,
        )?;
    }
    Ok(files)
}

/// Rebuilds a recorded plan or prompt version from a committed blob with the same digest.
pub(super) fn committed_source_version(
    root: &Path,
    path: &Path,
    expected: &str,
    git_base: Option<&str>,
) -> Option<Vec<u8>> {
    let relative = path.strip_prefix(root).ok()?.to_str()?.replace('\\', "/");
    let mut revisions = Vec::new();
    let range = match git_base {
        Some(base) => {
            if !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let base = cleanup_revision(root, base)?;
            let range = format!("{base}..HEAD");
            revisions.push(base);
            range
        }
        None => "HEAD".into(),
    };
    let pathspec = format!(":(literal){relative}");
    let log = cleanup_git(
        root,
        &[
            "log",
            "--full-history",
            "--format=%H",
            &range,
            "--",
            &pathspec,
        ],
    )?;
    revisions.extend(String::from_utf8_lossy(&log).lines().map(str::to_owned));
    revisions.into_iter().find_map(|revision| {
        cleanup_git(
            root,
            &["cat-file", "blob", &format!("{revision}:{relative}")],
        )
        .filter(|bytes| digest_bytes(bytes) == expected)
    })
}

/// Collects the plan and prompt versions one run or criterion manifest record names. Each version
/// must come from its recorded snapshot, the identical current file, or a committed blob.
pub(super) fn recorded_source_versions(
    content: &Value,
    root: &Path,
    git_base: Option<&str>,
    files: &mut BTreeSet<PathBuf>,
    historical: &mut HistoricalSources,
    missing: &mut BTreeSet<String>,
    removed: &mut RemovedSources<'_>,
) -> Result<(), CaptureError> {
    for kind in ["source", "prompt"] {
        let (Some(path), Some(expected)) = (
            content[format!("{kind}_path")]
                .as_str()
                .filter(|path| !path.is_empty()),
            content[format!("{kind}_sha256")].as_str(),
        ) else {
            continue;
        };
        let mut path = removed.locate(root, path);
        if removed.refer(&path, Some(expected))? {
            continue;
        }
        check_archive_path(&path)?;
        if path.exists() {
            path = path.canonicalize()?;
        }
        let matches = |text: &str| digest_bytes(text.as_bytes()) == expected;
        let snapshot = format!("{kind}_snapshot");
        let bytes = if let Some(text) = content[&snapshot].as_str() {
            if !matches(text) {
                return Err(archive_error(format!(
                    "historical source snapshot mismatch: {}",
                    path.display()
                )));
            }
            Some(text.as_bytes().to_vec())
        } else {
            content["documentation_binding"][&snapshot]
                .as_str()
                .filter(|text| matches(text))
                .map(|text| text.as_bytes().to_vec())
                .or_else(|| {
                    fs::read(&path)
                        .ok()
                        .filter(|bytes| digest_bytes(bytes) == expected)
                })
                .or_else(|| committed_source_version(root, &path, expected, git_base))
        };
        match bytes {
            Some(bytes) => {
                files.insert(path.clone());
                historical.insert((path, expected.to_owned()), bytes);
            }
            None => {
                missing.insert(format!("{} sha256 {expected}", path.display()));
            }
        }
    }
    Ok(())
}

/// What one archive collects. `referenced` items come unchanged from the prior proof.
pub(super) struct CollectedSources {
    pub(super) files: BTreeSet<PathBuf>,
    pub(super) historical: HistoricalSources,
    referenced: Vec<ArchivedSource>,
}

/// The path without the Windows verbatim prefix, so recorded and archived spellings compare.
pub(super) fn comparable_path(path: &Path) -> PathBuf {
    path.to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .map_or_else(|| path.to_path_buf(), PathBuf::from)
}

pub(super) fn removed_source_path(prior: &ArchiveProof, path: &Path) -> bool {
    comparable_path(path).starts_with(comparable_path(&prior.source_worktree))
        && !prior.source_worktree.exists()
}

/// Whether a proof holds the bytes of an item, itself or through its verified bodies.
pub(super) fn holds_source(proof: &ArchiveProof, source: &ArchivedSource) -> bool {
    source.content.is_some()
        || proof.schema_version == BOUNDARY_SCHEMA && source.original_sha256.is_some()
}

/// The prior item that stands for a path of the removed source worktree. A recorded digest must
/// match an item of the prior proof, current or earlier.
pub(super) fn prior_source<'a>(
    prior: &'a ArchiveProof,
    path: &Path,
    expected: Option<&str>,
) -> Option<&'a ArchivedSource> {
    let path = comparable_path(path);
    prior.archive_set.iter().find(|source| {
        comparable_path(&source.path) == path
            && holds_source(prior, source)
            && match expected {
                Some(expected) => source.original_sha256.as_deref() == Some(expected),
                None => source.class == SourceClass::Live,
            }
    })
}

/// Collects references into the prior proof for paths of the removed source worktree. Such a path
/// is never read and its archived bytes are never redacted again.
pub(super) struct RemovedSources<'a> {
    pub(super) prior: Option<&'a ArchiveProof>,
    pub(super) referenced: BTreeMap<(PathBuf, &'static str, Option<String>), ArchivedSource>,
    /// Set while reading a record that the removed worktree wrote, whose relative paths belong
    /// to that worktree.
    pub(super) origin: Option<PathBuf>,
}

/// Key label of a terminal ZIP member that no record has named yet. It is never a proof source.
pub(super) const ARCHIVED_CANDIDATE: &str = "terminal-zip-member";

impl RemovedSources<'_> {
    /// Notes whether the record is one the prior proof already holds unchanged.
    pub(super) fn enter_record(&mut self, record: &Path, bytes: &[u8]) {
        let digest = digest_bytes(bytes);
        self.origin = self
            .prior
            .filter(|prior| !prior.source_worktree.exists())
            .filter(|prior| prior_source(prior, record, Some(&digest)).is_some())
            .map(|prior| prior.source_worktree.clone());
    }

    /// Resolves a recorded path against the worktree that wrote it.
    pub(super) fn locate(&self, root: &Path, recorded: &str) -> PathBuf {
        match &self.origin {
            Some(origin) if Path::new(recorded).is_relative() => origin.join(recorded),
            _ => root.join(recorded),
        }
    }

    /// Returns whether another verified archive answers for the path. An absent runtime file
    /// that the terminal ZIP lists with the recorded digest is covered by it. A path of the
    /// removed worktree that the prior proof does not hold with the recorded digest refuses.
    pub(super) fn refer(
        &mut self,
        path: &Path,
        expected: Option<&str>,
    ) -> Result<bool, CaptureError> {
        let archived = self
            .referenced
            .iter()
            .find(|((member, label, digest), _)| {
                *label == ARCHIVED_CANDIDATE
                    && comparable_path(member) == comparable_path(path)
                    && expected.is_none_or(|expected| digest.as_deref() == Some(expected))
            })
            .map(|(_, source)| source.clone());
        if let Some(source) = archived {
            if fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                self.referenced.insert(
                    (
                        source.path.clone(),
                        source.class.label(),
                        source.original_sha256.clone(),
                    ),
                    source,
                );
                return Ok(true);
            }
        }
        let Some(prior) = self.prior.filter(|prior| removed_source_path(prior, path)) else {
            return Ok(false);
        };
        let source = prior_source(prior, path, expected).ok_or_else(|| {
            archive_error(format!(
                "removed source is not in the prior proof: {}",
                path.display()
            ))
        })?;
        self.referenced.insert(
            (
                source.path.clone(),
                source.class.label(),
                source.original_sha256.clone(),
            ),
            source.clone(),
        );
        Ok(true)
    }
}
/// Sources that a proof refers to without reading them, by path, class label and digest.
pub(super) type ReferencedSources =
    BTreeMap<(PathBuf, &'static str, Option<String>), ArchivedSource>;

/// The runtime files of the source worktree that the verified terminal ZIP holds, as candidate
/// digest-only sources. Only a run with a success handoff and a verified ZIP, archived at this
/// worktree, has any.
pub(super) fn terminal_coverage(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<ReferencedSources, CaptureError> {
    let mut covered = BTreeMap::new();
    let Some(terminal) = boundary_terminal_archive(common, root, run, scope)? else {
        return Ok(covered);
    };
    if terminal["source_worktree"] != json!(root) {
        return Ok(covered);
    }
    let selection = saved_selection(common, run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let runtime = comparable_path(&root.join(".dev").join("pipeline"));
    for item in selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?
        .values()
    {
        for origin in item["origins"].as_array().into_iter().flatten() {
            let (Some(path), Some(original), Some(length)) = (
                origin["recipe"]["file"].as_str(),
                origin["original_sha256"].as_str(),
                origin["original_length"].as_u64(),
            ) else {
                continue;
            };
            let path = Path::new(path);
            let key = comparable_path(path);
            let plain = key
                .components()
                .all(|part| part != std::path::Component::ParentDir);
            if !plain || !key.starts_with(&runtime) {
                continue;
            }
            let source = ArchivedSource {
                class: SourceClass::Live,
                path: path.to_path_buf(),
                original_sha256: Some(original.to_owned()),
                original_length: usize::try_from(length)
                    .map_err(|_| archive_error("archived length is out of range"))?,
                content: None,
                archived_sha256: item["sha256"].as_str().map(str::to_owned),
            };
            covered.insert(
                (
                    source.path.clone(),
                    ARCHIVED_CANDIDATE,
                    source.original_sha256.clone(),
                ),
                source,
            );
        }
    }
    Ok(covered)
}

/// Returns the current files in scope and, for schema 2, every recorded earlier version. Schema 1
/// keeps the original rule that each recorded digest matches the current file.
pub(super) fn archive_source_files(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    selected: &BTreeSet<String>,
    schema: u32,
    prior: Option<&ArchiveProof>,
) -> Result<CollectedSources, CaptureError> {
    let mut files = archive_primary_files(common, root, run, scope, selected)?;
    let mut historical = HistoricalSources::new();
    let mut missing = BTreeSet::new();
    let mut removed = RemovedSources {
        prior,
        referenced: terminal_coverage(common, root, run, scope)?,
        origin: None,
    };
    let git_base = match EvidenceStore::open(common)?.read(run, "run") {
        Ok(record) => record.content["git_base"]
            .as_str()
            .filter(|base| *base != "unknown")
            .map(str::to_owned),
        Err(pipeline::usage::StoreError::NotFound(_)) => None,
        Err(error) => return Err(error.into()),
    };
    let mut inspected = BTreeSet::new();
    loop {
        let pending: Vec<_> = files.difference(&inspected).cloned().collect();
        if pending.is_empty() {
            break;
        }
        for path in pending {
            inspected.insert(path.clone());
            let store_manifest = path.to_string_lossy().ends_with(".manifest.json")
                && (path.starts_with(common.join("gal/evidence/v1"))
                    || path.starts_with(common.join("gal/usage/v1")));
            if fs::symlink_metadata(&path).is_ok_and(|metadata| linked_metadata(&metadata)) {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                let parsed = if captured_process_output(&path) {
                    None
                } else {
                    serde_json::from_slice::<Value>(&bytes).ok()
                };
                if let Some(mut value) = parsed {
                    removed.enter_record(&path, &bytes);
                    if store_manifest {
                        let id = value["record_id"]
                            .as_str()
                            .ok_or_else(|| archive_error("malformed source manifest"))?;
                        correction_store_id(&json!(id))?;
                        let record_path = path.with_file_name(format!("{id}.record.json"));
                        check_archive_path(&record_path)?;
                        if value["digest"].as_str()
                            != Some(digest_bytes(&fs::read(&record_path)?).as_str())
                        {
                            return Err(archive_error("source manifest digest mismatch"));
                        }
                    }
                    if let Some(cleaned) = cleaned_host_artifacts(&path, &bytes, root, run, scope)?
                    {
                        let state = std::mem::take(&mut value["state"]);
                        registered_archive_paths(
                            &state,
                            root,
                            &mut files,
                            &mut historical,
                            &mut removed,
                            Some(&cleaned),
                        )?;
                    }
                    if schema >= ARCHIVE_SCHEMA
                        && store_manifest_record(common, &path)
                        && matches!(
                            value["source_kind"].as_str(),
                            Some("run" | "criterion-manifest")
                        )
                    {
                        recorded_source_versions(
                            &value["content"],
                            root,
                            git_base.as_deref(),
                            &mut files,
                            &mut historical,
                            &mut missing,
                            &mut removed,
                        )?;
                        // The recorded version is verified above, not against the current file.
                        if let Some(content) = value["content"].as_object_mut() {
                            content.remove("source_sha256");
                        }
                    }
                    registered_archive_paths(
                        &value,
                        root,
                        &mut files,
                        &mut historical,
                        &mut removed,
                        None,
                    )?;
                } else if store_manifest {
                    return Err(archive_error("malformed source manifest"));
                }
            }
        }
    }
    if files
        .iter()
        .any(|path| path.starts_with(archive_root(common)))
    {
        return Err(archive_error("archive proof cannot include itself"));
    }
    if !missing.is_empty() {
        return Err(archive_error(format!(
            "missing historical source versions: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    if schema < ARCHIVE_SCHEMA {
        historical.clear();
    }
    Ok(CollectedSources {
        files,
        historical,
        referenced: removed
            .referenced
            .into_iter()
            .filter(|((_, label, _), _)| *label != ARCHIVED_CANDIDATE)
            .map(|(_, source)| source)
            .collect(),
    })
}

pub(super) fn store_manifest_record(common: &Path, path: &Path) -> bool {
    path.starts_with(common.join("gal/evidence/v1"))
        && path.to_string_lossy().ends_with(".record.json")
}

/// Secret values to redact from archived text, longest first. The archiving process reads its
/// environment once, so every archived source in one process uses the same list.
pub(super) fn archive_secrets() -> &'static [String] {
    static SECRETS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    SECRETS.get_or_init(|| archive_secrets_from(std::env::vars()))
}

/// Selects secret values from environment pairs and orders them by descending length. The sort is
/// stable, so equal-length values keep their environment order.
pub(super) fn archive_secrets_from(vars: impl Iterator<Item = (String, String)>) -> Vec<String> {
    let mut secrets: Vec<_> = vars
        .filter(|(key, value)| {
            let key = key.to_ascii_uppercase();
            !value.is_empty()
                && (key.ends_with("_TOKEN")
                    || key.ends_with("_SECRET")
                    || key.ends_with("_PASSWORD")
                    || key.ends_with("_API_KEY")
                    || key == "GAL_ARCHIVE_KNOWN_SECRET")
        })
        .map(|(_, value)| value)
        .collect();
    secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
    secrets
}

/// Compiles a constant redaction pattern once per process.
pub(super) fn archive_regex(
    cell: &'static std::sync::OnceLock<regex::Regex>,
    pattern: &str,
) -> &'static regex::Regex {
    cell.get_or_init(|| regex::Regex::new(pattern).expect("constant redaction regex"))
}

pub(super) fn archive_redact(text: &str) -> String {
    archive_redact_with(text, archive_secrets())
}

pub(super) fn archive_redact_with(text: &str, secrets: &[String]) -> String {
    static HEADERS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CREDENTIALS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static FLAGS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TOKENS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let mut text = text.to_owned();
    for secret in secrets {
        text = text.replace(secret.as_str(), "<redacted>");
    }
    let headers = archive_regex(
        &HEADERS,
        r"(?im)(authorization\s*[:=]\s*|proxy-authorization\s*[:=]\s*)[^\r\n]+",
    );
    text = headers.replace_all(&text, "${1}<redacted>").into_owned();
    let credentials = archive_regex(
        &CREDENTIALS,
        r#"(?i)((?:[a-z0-9_]*[_-])?(?:api[_-]?key|token|secret|password|passwd)[\"']?\s*[:=]\s*[\"']?)[^\s\"',;}]+"#,
    );
    text = credentials
        .replace_all(&text, "${1}<redacted>")
        .into_owned();
    let flags = archive_regex(
        &FLAGS,
        r#"(?i)(--(?:api[-_]?key|token|secret|password|authorization)(?:=|\s+)[\"']?)[^\s\"']+"#,
    );
    text = flags.replace_all(&text, "${1}<redacted>").into_owned();
    let tokens = archive_regex(
        &TOKENS,
        r"\b(?:sk-[A-Za-z0-9_-]+|gh[pousr]_[A-Za-z0-9_]+)\b",
    );
    tokens.replace_all(&text, "<redacted>").into_owned()
}

pub(super) fn redact_archive_value(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let key = key.to_ascii_lowercase().replace('-', "_");
                if matches!(
                    key.as_str(),
                    "authorization"
                        | "proxy_authorization"
                        | "token"
                        | "secret"
                        | "password"
                        | "passwd"
                        | "api_key"
                        | "apikey"
                ) || key.ends_with("_api_key")
                    || key.ends_with("_secret")
                    || key.ends_with("_password")
                    || key.ends_with("_token")
                {
                    *value = json!("<redacted>");
                } else {
                    redact_archive_value(value);
                }
            }
        }
        Value::Array(values) => {
            let bytes: Option<Vec<u8>> = values
                .iter()
                .map(|value| value.as_u64().and_then(|value| u8::try_from(value).ok()))
                .collect();
            if let Some(text) = bytes.and_then(|bytes| String::from_utf8(bytes).ok()) {
                let redacted = archive_redact(&text);
                if redacted != text {
                    *values = redacted.bytes().map(|byte| json!(byte)).collect();
                    return;
                }
            }
            let mut secret_argument = false;
            for value in values {
                if secret_argument {
                    *value = json!("<redacted>");
                    secret_argument = false;
                    continue;
                }
                secret_argument = value.as_str().is_some_and(|arg| {
                    matches!(
                        arg.to_ascii_lowercase().as_str(),
                        "--api-key"
                            | "--api_key"
                            | "--token"
                            | "--secret"
                            | "--password"
                            | "--authorization"
                    )
                });
                redact_archive_value(value);
            }
        }
        Value::String(text) => *text = archive_redact(text),
        _ => {}
    }
}

pub(super) fn archived_source(
    class: SourceClass,
    path: &Path,
    bytes: &[u8],
) -> Result<ArchivedSource, CaptureError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| archive_error(format!("non-text archive source: {}", path.display())))?;
    let content = if let Ok(mut value) = serde_json::from_str::<Value>(text) {
        redact_archive_value(&mut value);
        String::from_utf8(archive_json(&value)?)
            .map_err(|error| archive_error(error.to_string()))?
    } else {
        archive_redact(text)
    };
    Ok(ArchivedSource {
        class,
        path: path.to_path_buf(),
        original_sha256: Some(digest_bytes(bytes)),
        original_length: bytes.len(),
        archived_sha256: Some(digest_bytes(content.as_bytes())),
        content: Some(content),
    })
}

pub(super) fn read_archive_sources(
    collected: &CollectedSources,
) -> Result<Vec<ArchivedSource>, CaptureError> {
    let CollectedSources {
        files,
        historical,
        referenced,
    } = collected;
    let live = files.iter().map(|path| {
        if fs::symlink_metadata(path).is_ok_and(|metadata| linked_metadata(&metadata)) {
            if let Some(parent) = path.parent() {
                check_archive_path(parent)?;
            }
            return read_link_node(path)?.archived(path);
        }
        check_archive_path(path)?;
        match fs::read(path) {
            Ok(bytes) => archived_source(SourceClass::Live, path, &bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ArchivedSource {
                class: SourceClass::Live,
                path: path.clone(),
                original_sha256: None,
                original_length: 0,
                content: None,
                archived_sha256: None,
            }),
            Err(error) => Err(error.into()),
        }
    });
    let earlier = historical
        .iter()
        .map(|((path, _), bytes)| archived_source(SourceClass::Historical, path, bytes));
    live.chain(earlier)
        .chain(referenced.iter().cloned().map(Ok))
        .collect()
}

/// Source identities that must stay unchanged. Archived digests depend on the redaction of the
/// archiving process, so a later re-read compares originals only.
pub(super) fn original_identities(
    sources: &[ArchivedSource],
) -> Vec<(&str, &Path, Option<&str>, usize)> {
    sources
        .iter()
        .map(|source| {
            (
                source.class.label(),
                source.path.as_path(),
                source.original_sha256.as_deref(),
                source.original_length,
            )
        })
        .collect()
}

pub(super) fn source_set_digest(
    schema: u32,
    sources: &[ArchivedSource],
) -> Result<String, CaptureError> {
    let identities: Vec<_> = sources
        .iter()
        .map(|source| {
            if schema < ARCHIVE_SCHEMA {
                json!([source.path, source.original_sha256, source.original_length])
            } else {
                json!([
                    source.class.label(),
                    source.path,
                    source.original_sha256,
                    source.original_length,
                    source.archived_sha256
                ])
            }
        })
        .collect();
    Ok(digest_bytes(&archive_json(&json!(identities))?))
}
pub(super) fn close_evidence_entry(common: &Path, entry: &str) -> Result<PathBuf, CaptureError> {
    correction_store_id(&json!(entry))?;
    let directory = common.join("gal/evidence/v1").join(entry);
    check_archive_path(&directory)?;
    fs::create_dir_all(&directory)?;
    check_archive_path(&directory.join(".lock"))?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(".lock"))?;
    file.try_lock_exclusive()
        .map_err(|_| archive_error("active evidence writer"))?;
    let marker = directory.join(".closed");
    check_archive_path(&marker)?;
    if !marker.exists() {
        archive_write(&marker, b"closed\n")?;
    }
    Ok(marker)
}

#[cfg(test)]
mod tests;
