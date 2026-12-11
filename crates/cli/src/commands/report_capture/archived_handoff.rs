use super::*;

/// Builds the single ZIP of one ended execution in the primary checkout. The first successful
/// source selection is saved, so a retry reuses its name, end time, sources and results. It
/// removes no source.
///
/// The operation lock is held only to read and to save the selection. The source scan, the
/// redaction and the ZIP run without it, because every worktree of the repository shares the lock
/// and these steps take minutes on a large execution.
pub(crate) fn assemble_run_archive(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<RunArchive, CaptureError> {
    let mut clock = ArchivePhaseClock::start("assemble");
    let (root, common, scope, terminal) = run_archive_context(worktree, identity)?;
    let primary = primary_checkout_root(&root, &common)?;
    clock.lap("context", 0);
    let saved = {
        let _operation = lock(&common)?;
        clock.lap("lock", 0);
        saved_selection(&common, &scope)?
    };
    clock.lap("saved_selection", usize::from(saved.is_some()));
    let manifest = match saved {
        Some(manifest) => manifest,
        None => {
            let manifest = select_run_archive(&common, &root, identity, &terminal)?;
            clock.lap("select_run_archive", 0);
            #[cfg(test)]
            tests::run_archive_select_hook();
            let _operation = lock(&common)?;
            clock.lap("lock", 0);
            let store = EvidenceStore::open(&common)?;
            // Another command may have saved a selection during the scan. The first saved
            // selection stays the only one, so this one is dropped.
            match saved_selection(&common, &scope)? {
                Some(first) => first,
                None => {
                    if retired_record(&store, &scope)?
                        .is_none_or(|record| record.content != terminal)
                    {
                        return Err(archive_error(
                            "the terminal record changed during the source selection",
                        ));
                    }
                    let operation = format!("op-{}", &digest_bytes(scope.as_bytes())[..16]);
                    let mut record = event(
                        &scope,
                        &operation,
                        SELECTION_EVENT,
                        "pipeline",
                        SELECTION_EVENT,
                        manifest.clone(),
                    );
                    record.recorded_at_unix_ms = record
                        .recorded_at_unix_ms
                        .max(manifest["cutoff_unix_ms"].as_u64().unwrap_or_default() + 1);
                    store.publish(&record)?;
                    clock.lap("publish_selection", 0);
                    manifest
                }
            }
        }
    };
    let bodies = run_archive_bodies(&common, &root, &manifest)?;
    clock.lap("bodies", bodies.len());
    let bytes = run_archive_zip(&manifest, &bodies)?;
    clock.lap("zip", bytes.len());
    let path = publish_run_archive(&primary, &manifest, &bytes)?;
    clock.lap("publish_zip", bytes.len());
    clock.total(bodies.len());
    Ok(RunArchive {
        path,
        sha256: digest_bytes(&bytes),
    })
}

/// Verifies the published ZIP of exactly this execution against its saved selection. It writes
/// nothing.
pub(crate) fn verify_run_archive(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<RunArchive, CaptureError> {
    let (root, common, scope, _) = run_archive_context(worktree, identity)?;
    let primary = primary_checkout_root(&root, &common)?;
    let manifest = saved_selection(&common, &scope)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let (kind, id) = identity.kind_and_id();
    if manifest["identity"] != json!({"kind":kind,"id":id})
        || manifest["source_worktree"] != json!(root)
    {
        return Err(archive_error("archive identity mismatch"));
    }
    let path = primary
        .join(".dev/reports/evidences")
        .join(run_archive_file_name(&manifest)?);
    check_archive_path(&path)?;
    let bytes = fs::read(&path).map_err(|error| {
        archive_error(format!("archive unavailable: {}: {error}", path.display()))
    })?;
    check_run_archive_bytes(&bytes, &manifest)?;
    Ok(RunArchive {
        path,
        sha256: digest_bytes(&bytes),
    })
}

/// What one cleanup of an archived execution did.
#[derive(Debug, Default)]
pub(crate) struct ArchivedCleanup {
    pub removed: Vec<PathBuf>,
    /// Items that stay because they could not be proven to be this execution's unchanged records,
    /// or could not be removed. A later call tries them again.
    pub incomplete: Vec<String>,
}

/// A file is possibly a write of a newer run when it changed after that run was associated. File
/// times can lag the clock of the record by a few milliseconds, so the margin keeps such files.
pub(super) const REUSE_MARGIN_MS: u128 = 100;

/// Removes the runtime files of one archived execution. Only members that the verified ZIP lists
/// below `.dev/pipeline/` and that still hold the archived bytes are removed. The ZIP, the plan,
/// the prompt, Context records, external outputs and live lock nodes are never touched. The
/// operation lock is held until the cleanup ends. A repeated call finishes what is left.
pub(crate) fn clean_archived_run(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<ArchivedCleanup, CaptureError> {
    let (root, common, scope, terminal) = run_archive_context(worktree, identity)?;
    let _operation = archive_operation_lock(&common)?;
    verify_run_archive(&root, identity)?;
    let selection = saved_selection(&common, &scope)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let plan = terminal["plan_scope"]
        .as_str()
        .ok_or_else(|| archive_error("terminal record lacks plan_scope"))?;
    correction_store_id(&json!(plan))?;
    let end = terminal["end_unix_ms"]
        .as_u64()
        .ok_or_else(|| archive_error("terminal record lacks end_unix_ms"))?;
    let store = EvidenceStore::open(&common)?;
    let pipeline_root = root.join(".dev").join("pipeline");
    let directory = pipeline_root.join(plan);
    let (kind, id) = identity.kind_and_id();

    let writers = if kind == "run" {
        archive_evidence_entries(&common, &root, id, plan)?
    } else {
        let mut writers = BTreeSet::from([scope.clone()]);
        writers.extend(chain_writer_entries(&store, &scope)?);
        writers
    };
    archive_writers_stopped(&common, &writers, &root, plan)?;

    let generations = run_generations(&store, &directory.join("preflight.receipt.md"))?;
    let newer = generations
        .iter()
        .filter(|record| {
            record.content["run_id"].as_str() != Some(id) && record.recorded_at_unix_ms >= end
        })
        .map(|record| u128::from(record.recorded_at_unix_ms))
        .min();
    // Link nodes are not ZIP members. Only a run that is the sole run of its scope owns them.
    // All of them are classified here, so an unsupported node refuses before any removal.
    let sole = kind == "run"
        && !generations.is_empty()
        && generations
            .iter()
            .all(|record| record.content["run_id"].as_str() == Some(id));
    check_archive_path(&directory)?;
    let mut links = if kind == "run" && directory.is_dir() {
        scope_link_nodes(&directory).map_err(archive_error)?
    } else {
        Vec::new()
    };
    links.retain(|(path, _)| !excluded_run_source(&root, path));

    let mut members: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    let items = selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    for origin in items
        .values()
        .flat_map(|item| item["origins"].as_array().into_iter().flatten())
        .filter(|origin| origin["membership"] == "run")
    {
        let (Some(path), Some(sha256)) = (
            origin["recipe"]["file"].as_str(),
            origin["original_sha256"].as_str(),
        ) else {
            continue;
        };
        let path = Path::new(path);
        let Ok(relative) = comparable_path(path)
            .strip_prefix(comparable_path(&pipeline_root))
            .map(Path::to_path_buf)
        else {
            continue;
        };
        let plain = relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        let path = pipeline_root.join(relative);
        if plain && !excluded_run_source(&root, &path) {
            members.entry(path).or_default().insert(sha256.to_owned());
        }
    }

    let unchanged_terminal = || -> Result<(), CaptureError> {
        if retired_record(&store, &scope)?.is_none_or(|record| record.content != terminal) {
            return Err(archive_error("the terminal record changed during cleanup"));
        }
        Ok(())
    };
    let mut cleanup = ArchivedCleanup::default();
    for (path, digests) in &members {
        unchanged_terminal()?;
        match remove_archived_member(path, digests, newer) {
            Ok(true) => cleanup.removed.push(path.clone()),
            Ok(false) => {}
            Err(reason) => cleanup
                .incomplete
                .push(format!("{}: {reason}", run_archive_label(&root, path))),
        }
    }
    // A link at a member path, or above one, replaced an archived record. Its member reports it.
    links.retain(|(path, _)| !members.keys().any(|member| member.starts_with(path)));
    for (path, node) in links {
        unchanged_terminal()?;
        let label = run_archive_label(&root, &path);
        if !sole {
            cleanup
                .incomplete
                .push(format!("{label}: link node of a shared scope"));
            continue;
        }
        match node.remove(&path) {
            Ok(()) => cleanup.removed.push(path),
            Err(error) => cleanup.incomplete.push(format!("{label}: {error}")),
        }
    }

    // Directories that this cleanup emptied. The scope directory and the lock nodes stay.
    if newer.is_none() {
        for path in members.keys().chain(&cleanup.removed) {
            for parent in path.ancestors().skip(1) {
                let below_scope = parent
                    .strip_prefix(&pipeline_root)
                    .is_ok_and(|relative| relative.components().count() > 1);
                // `remove_dir` fails on a directory that still holds anything.
                if !below_scope
                    || check_archive_path(parent).is_err()
                    || (parent.exists() && fs::remove_dir(parent).is_err())
                {
                    break;
                }
            }
        }
    }
    Ok(cleanup)
}

/// Removes one archived member. `false` means that it is already gone.
pub(super) fn remove_archived_member(
    path: &Path,
    digests: &BTreeSet<String>,
    newer: Option<u128>,
) -> Result<bool, CaptureError> {
    check_archive_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(archive_error("the path no longer names a file"));
    }
    if let Some(newer) = newer {
        let modified = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(|error| archive_error(error.to_string()))?
            .as_millis();
        if modified + REUSE_MARGIN_MS >= newer {
            return Err(archive_error("a newer run may have reused the path"));
        }
    }
    if !digests.contains(&digest_bytes(&fs::read(path)?)) {
        return Err(archive_error("the content changed after the archive"));
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The evidence entries of every operation of one preflight refusal chain.
pub(super) fn chain_writer_entries(
    store: &EvidenceStore,
    root_entry: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    Ok(entries(store, root_entry)?
        .iter()
        .filter_map(|record| entry_id(&record.operation_id).ok())
        .collect())
}

/// Publishes the ZIP of an execution that has a terminal record, then removes its runtime files.
/// A ZIP that already verifies is kept, so a retry finishes the cleanup from it.
pub(crate) fn archive_pipeline_terminal(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<(RunArchive, ArchivedCleanup), CaptureError> {
    let archive = match verify_run_archive(worktree, identity) {
        Ok(archive) => archive,
        Err(_) => assemble_run_archive(worktree, identity)?,
    };
    let cleanup = clean_archived_run(worktree, identity)?;
    Ok((archive, cleanup))
}

/// Archives on request, for an interrupted closeout, an abandoned run or a refused preflight
/// chain. Only an abandonment and a refusal chain create the terminal record here.
pub(crate) fn request_terminal_archive(
    worktree: &Path,
    prompt: &Path,
    identity: &ArchiveIdentity,
    abandon: bool,
) -> Result<(RunArchive, ArchivedCleanup), CaptureError> {
    let root = worktree.canonicalize()?;
    let common = pipeline::support::git_dir::git_common_dir_in(&root)
        .map_err(CaptureError)?
        .canonicalize()?;
    let scope =
        crate::commands::run_state::plan_input::resolve_scope(prompt).map_err(CaptureError)?;
    let evidence_scope = identity.evidence_scope()?;
    let store = EvidenceStore::open(&common)?;
    let recorded = retired_record(&store, &evidence_scope)?;
    if recorded
        .as_ref()
        .is_some_and(|record| record.content["plan_scope"] != json!(scope))
    {
        return Err(archive_error("the terminal record names another plan"));
    }
    match identity {
        ArchiveIdentity::Run(run) if abandon => {
            if recorded.is_none() {
                let writers = archive_evidence_entries(&common, &root, run, &scope)?;
                archive_writers_stopped(&common, &writers, &root, &scope)?;
            }
            record_pipeline_terminal(&root, prompt, run, "abandoned")?;
        }
        ArchiveIdentity::Run(_) if recorded.is_none() => {
            return Err(archive_error(
                "this run has no terminal record; only --abandon ends a resumable run",
            ));
        }
        ArchiveIdentity::Entry(operation) if recorded.is_none() => {
            let _operation = lock(&common)?;
            verify_entry_parent(&store, &root, &scope, operation)?;
            let writers = chain_writer_entries(&store, &evidence_scope)?;
            archive_writers_stopped(&common, &writers, &root, &scope)?;
            let ended = now();
            let mut record = event(
                &evidence_scope,
                operation,
                TERMINAL_EVENT,
                "pipeline",
                TERMINAL_EVENT,
                json!({"plan_scope":scope,"source_worktree":root,"outcome":"refused",
                    "end_unix_ms":ended,"cutoff_unix_ms":ended}),
            );
            record.recorded_at_unix_ms = ended;
            store.publish(&record)?;
        }
        _ => {}
    }
    archive_pipeline_terminal(&root, identity)
}

/// Prints the result of a terminal archive step. A failure keeps the identity and a retry
/// command in view. `true` means that the ZIP exists and nothing of this execution is left.
pub(crate) fn report_terminal_archive(
    prompt: &Path,
    identity: &ArchiveIdentity,
    result: Result<(RunArchive, ArchivedCleanup), CaptureError>,
) -> bool {
    let (kind, id) = identity.kind_and_id();
    let (field, option) = match kind {
        "run" => ("run_id", "--run"),
        _ => ("entry_operation_id", "--entry-operation"),
    };
    let retry = format!(
        "retry: gal finalize-check {} --archive --boundary pipeline-terminal {option} {id}",
        prompt.display()
    );
    match result {
        Ok((archive, cleanup)) => {
            println!("evidence_zip: {}", archive.path.display());
            for item in &cleanup.incomplete {
                eprintln!("cleanup_incomplete: {item}");
            }
            if !cleanup.incomplete.is_empty() {
                eprintln!("{retry}");
            }
            cleanup.incomplete.is_empty()
        }
        Err(error) => {
            eprintln!("pipeline archive failed: {error}");
            eprintln!("{field}: {id}");
            eprintln!("{retry}");
            false
        }
    }
}

/// The run of the latest generation at the receipt location of `scope`, retired or not. `None`
/// means that no run is associated with that location.
pub(crate) fn latest_scope_run(
    worktree: &Path,
    scope: &str,
) -> Result<Option<String>, CaptureError> {
    let root = worktree.canonicalize()?;
    let common = pipeline::support::git_dir::git_common_dir_in(&root).map_err(CaptureError)?;
    let receipt = root
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");
    Ok(run_generations(&EvidenceStore::open(&common)?, &receipt)?
        .pop()
        .and_then(|record| record.content["run_id"].as_str().map(str::to_owned)))
}

/// Whether a handback check of `run` observed exactly this receipt text. A receipt that an
/// earlier run left at the same scope has no such observation.
pub(crate) fn handback_observed(
    worktree: &Path,
    run: &str,
    receipt: &str,
) -> Result<bool, CaptureError> {
    let common = pipeline::support::git_dir::git_common_dir_in(worktree).map_err(CaptureError)?;
    Ok(entries(&EvidenceStore::open(&common)?, run)?
        .iter()
        .any(|record| {
            record.source_kind == "transition"
                && record.content["request"]["command"] == "pipeline-handback-check"
                && record.content["detail"]["receipt_text"] == receipt
        }))
}

/// The archived handback receipt of the latest run at `scope` when it ended with a design defect,
/// with the path of its verified ZIP. The receipt is for display only: it authorizes nothing.
pub(crate) fn read_archived_stop_receipt(
    worktree: &Path,
    scope: &str,
) -> Result<Option<(Vec<u8>, PathBuf)>, CaptureError> {
    let Ok(root) = worktree.canonicalize() else {
        return Ok(None);
    };
    let Ok(common) = pipeline::support::git_dir::git_common_dir_in(&root) else {
        return Ok(None);
    };
    if !common.join("gal/evidence/v1").is_dir() {
        return Ok(None);
    }
    let common = common.canonicalize()?;
    let Some(run) = latest_scope_run(&root, scope)? else {
        return Ok(None);
    };
    let store = EvidenceStore::open(&common)?;
    if retired_record(&store, &run)?
        .is_none_or(|record| record.content["outcome"] != "design-defect")
    {
        return Ok(None);
    }
    let archive = verify_run_archive(&root, &ArchiveIdentity::Run(run.clone()))?;
    let selection = saved_selection(&common, &run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let items = selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let bytes = fs::read(&archive.path)?;
    if digest_bytes(&bytes) != archive.sha256 {
        return Err(archive_error("archive changed while it was read"));
    }
    let receipt = archived_scope_files(&root, scope, &bytes, items)?
        .remove("pipeline-handback-check.receipt.md")
        .ok_or_else(|| archive_error("the archive holds no handback receipt"))?;
    // Only a receipt of the design stop itself is replayed. Any other decision keeps the
    // success handoff rules, which refuse this run.
    let design = String::from_utf8_lossy(&receipt)
        .lines()
        .any(|line| line == "decision: design-defect");
    Ok(design.then_some((receipt, archive.path)))
}

/// The verified success handoff of the retired run at one scope, with the files that stay
/// readable after its live scope is gone.
pub(crate) struct ArchivedHandoff {
    pub run_id: String,
    /// Digest that later operations cite as their success handoff.
    pub sha256: String,
    pub coordinator_path: Option<String>,
    coordinator_revision: Option<u64>,
    coordinator_commit: Option<String>,
    head: String,
    /// Original and stored digests of the two pipeline receipts.
    receipts: Vec<(&'static str, [String; 2])>,
    /// Archived bytes by path below the scope directory.
    pub(super) files: BTreeMap<String, Vec<u8>>,
    /// Set when a newer private generation of the worktree, not the executable that ended the
    /// pipeline, verified the handoff.
    pub rebind: Option<ReceiptRebind>,
}

pub(crate) use pipeline::receipt::envelope::ReceiptRebind;

/// The executable that a coordinator binding must name when `executable` is the one being
/// checked, as a path and SHA-256. After a verified rebind, the coordinator still names the
/// executable that ended the pipeline, and the newer generation answers for it. This is the only
/// place that maps the `to` side of a rebind back to its `from` side. Both sides are compared by
/// path and SHA-256.
pub(crate) fn coordinator_executable<'a>(
    executable: (&'a str, &'a str),
    rebind: Option<&'a ReceiptRebind>,
) -> (&'a str, &'a str) {
    match rebind {
        Some(rebind)
            if (
                rebind.to_executable_path.as_str(),
                rebind.to_executable_sha256.as_str(),
            ) == executable =>
        {
            (
                rebind.from_executable_path.as_str(),
                rebind.from_executable_sha256.as_str(),
            )
        }
        _ => executable,
    }
}

/// The commit that the running executable was built from: the full SHA, with `-dirty` appended
/// when the tree had uncommitted changes outside `.dev/`, or empty when the build had no git. The
/// baked value carries `#` padding to a fixed width.
pub(super) fn build_commit() -> &'static str {
    const FIELD: &str = env!("GAL_GIT_COMMIT");
    // `black_box` keeps the optimizer from folding the field, so a rewritten copy reads its own
    // value.
    std::hint::black_box(FIELD).trim_end_matches('#')
}

/// Refuses a rebind unless `built_from`, the build commit of the running executable, describes
/// the code it runs and contains the verified `head`. Ancestor-or-equal is enough.
pub(super) fn check_rebind_order(root: &Path, head: &str, built_from: &str) -> Result<(), String> {
    if built_from.is_empty() {
        return Err("the running generation carries no build commit".into());
    }
    if built_from.ends_with("-dirty") {
        return Err("the running generation was built from a tree with uncommitted changes".into());
    }
    if built_from.len() != 40 || !built_from.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("the build commit of the running generation is not a full SHA".into());
    }
    if cleanup_revision(root, built_from).as_deref() != Some(built_from) {
        return Err("the build commit of the running generation is not in this repository".into());
    }
    if cleanup_git(root, &["merge-base", "--is-ancestor", head, built_from]).is_none() {
        return Err(
            "the running generation was not built from a commit that contains the verified head"
                .into(),
        );
    }
    Ok(())
}

impl ArchivedHandoff {
    pub(crate) fn archived_coordinator(
        &self,
    ) -> Result<pipeline::coordinator::CoordinatorState, CaptureError> {
        let bytes = self
            .files
            .get("coordinator.json")
            .ok_or_else(|| archive_error("the success handoff holds no coordinator"))?;
        serde_json::from_slice(bytes)
            .map_err(|error| archive_error(format!("coordinator malformed: {error}")))
    }

    pub(crate) fn handback_receipt(&self) -> Option<&[u8]> {
        self.files
            .get("pipeline-handback-check.receipt.md")
            .map(Vec::as_slice)
    }

    /// Refuses receipt text that disagrees with the success handoff. `name` is the file name of
    /// the receipt: a pipeline receipt must also be the exact archived receipt.
    pub(crate) fn check_receipt(&self, name: &str, text: &str) -> Result<(), CaptureError> {
        if let Some((_, digests)) = self.receipts.iter().find(|(known, _)| *known == name) {
            if !digests.contains(&digest_bytes(text.as_bytes())) {
                return Err(archive_error("receipt differs from the success handoff"));
            }
        }
        let field = |name: &str| receipt_field(text, name).map_err(CaptureError);
        let revision = self.coordinator_revision.map(|value| value.to_string());
        // Only the handback receipt carries a decision, and only its head is the verified one.
        let head = field("decision")?.map(|_| self.head.as_str());
        for (key, expected) in [
            ("run_id", Some(self.run_id.as_str())),
            ("coordinator_revision", revision.as_deref()),
            ("coordinator_commit", self.coordinator_commit.as_deref()),
            ("head", head),
        ] {
            if let (Some(actual), Some(expected)) = (field(key)?, expected) {
                if actual != expected {
                    return Err(archive_error(format!(
                        "receipt {key} differs from the success handoff"
                    )));
                }
            }
        }
        Ok(())
    }
}

pub(super) const SUPERSEDED_GENERATION_MESSAGE: &str =
    "a newer run generation exists at this scope";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScopeFileError {
    Superseded(String),
    Other(String),
}

impl ScopeFileError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Superseded(msg) | Self::Other(msg) => msg,
        }
    }
}

/// Returns the success handoff of the retired run at `scope` after both its ZIP and the handoff
/// verify. `None` means that no run at this scope was retired, so live-file rules apply. A
/// retired run that fails any check is an error and never falls back to another binding.
///
/// The running executable must be the one that the handoff names. A newer generation is refused.
pub(crate) fn read_archived_handoff(
    worktree: &Path,
    scope: &str,
) -> Result<Option<ArchivedHandoff>, CaptureError> {
    read_archived_handoff_typed(worktree, scope, Rebind::Refuse)
        .map_err(ArchivedHandoffError::into_capture)
}

/// [`read_archived_handoff`] for the finalize verification path only. A newer private generation
/// of the worktree may verify the handoff, and the result then carries the rebind in
/// [`ArchivedHandoff::rebind`].
pub(crate) fn read_archived_handoff_for_finalize(
    worktree: &Path,
    scope: &str,
) -> Result<Option<ArchivedHandoff>, CaptureError> {
    read_archived_handoff_typed(worktree, scope, Rebind::Accept)
        .map_err(ArchivedHandoffError::into_capture)
}

/// Whether a caller accepts a success handoff that a newer generation verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rebind {
    Refuse,
    Accept,
}

/// Why a retired run at a scope cannot answer for a missing file.
#[derive(Debug)]
pub(super) enum ArchivedHandoffError {
    /// A newer run generation exists at this scope.
    Superseded,
    /// Any other refusal or read failure.
    Capture(CaptureError),
}

impl ArchivedHandoffError {
    fn into_capture(self) -> CaptureError {
        match self {
            Self::Superseded => archive_error(SUPERSEDED_GENERATION_MESSAGE),
            Self::Capture(error) => error,
        }
    }
}

impl From<CaptureError> for ArchivedHandoffError {
    fn from(error: CaptureError) -> Self {
        Self::Capture(error)
    }
}

impl From<StoreError> for ArchivedHandoffError {
    fn from(error: StoreError) -> Self {
        Self::Capture(error.into())
    }
}

impl From<std::io::Error> for ArchivedHandoffError {
    fn from(error: std::io::Error) -> Self {
        Self::Capture(error.into())
    }
}

pub(super) fn read_archived_handoff_typed(
    worktree: &Path,
    scope: &str,
    policy: Rebind,
) -> Result<Option<ArchivedHandoff>, ArchivedHandoffError> {
    let Ok(root) = worktree.canonicalize() else {
        return Ok(None);
    };
    let Ok(common) = pipeline::support::git_dir::git_common_dir_in(&root) else {
        return Ok(None);
    };
    if !common.join("gal/evidence/v1").is_dir() {
        return Ok(None);
    }
    let common = common.canonicalize()?;
    let directory = root.join(".dev").join("pipeline").join(scope);
    let store = EvidenceStore::open(&common)?;
    let generations = run_generations(&store, &directory.join("preflight.receipt.md"))?;
    let mut retired = None;
    for (index, generation) in generations.iter().enumerate() {
        let Some(run) = generation.content["run_id"].as_str() else {
            continue;
        };
        if let Some(record) = retired_record(&store, run)? {
            retired = Some((index, run.to_owned(), record.content));
        } else if saved_selection(&common, run)?.is_some() {
            // Only an ended run has a selection, so its terminal record was removed.
            return Err(archive_error("the success handoff is missing").into());
        }
    }
    let Some((index, run, terminal)) = retired else {
        return Ok(None);
    };
    if index + 1 != generations.len() {
        return Err(ArchivedHandoffError::Superseded);
    }
    let handoff = &terminal["handoff"];
    if terminal["outcome"] != "goal-verified" || !handoff.is_object() {
        return Err(archive_error("the retired run has no success handoff").into());
    }
    if [&terminal, handoff].iter().any(|content| {
        content["run_id"] != json!(run)
            || content["plan_scope"] != json!(scope)
            || content["source_worktree"] != json!(root)
    }) {
        return Err(archive_error("success handoff scope, run or worktree mismatch").into());
    }
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| archive_error("malformed success handoff"))
    };

    let executable = std::env::current_exe()?.canonicalize()?;
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: text(&handoff["binding_scope"])?,
        worktree_root: crate::commands::pipeline_execution::binding_path_text(&root),
        executable_path: crate::commands::pipeline_execution::binding_path_text(&executable),
        executable_sha256: digest_bytes(&fs::read(&executable)?),
    };
    let recorded = pipeline::coordinator::ExecutionBinding {
        executable_path: text(&handoff["executable_path"])?,
        executable_sha256: text(&handoff["executable_sha256"])?,
        ..binding.clone()
    };
    let binding_digest =
        |binding: &pipeline::coordinator::ExecutionBinding| -> Result<Value, CaptureError> {
            Ok(json!(binding
                .digest()
                .map_err(|error| archive_error(error.to_string()))?))
        };
    if handoff["execution_binding_sha256"] != binding_digest(&recorded)? {
        return Err(archive_error("success handoff executable binding mismatch").into());
    }
    let head = text(&handoff["head"])?;
    let rebind = if recorded == binding {
        None
    } else if policy == Rebind::Refuse {
        return Err(archive_error("success handoff executable binding mismatch").into());
    } else {
        let refused = |why: &str| -> ArchivedHandoffError {
            archive_error(format!(
                "success handoff executable binding mismatch: {why}"
            ))
            .into()
        };
        let generation = crate::commands::pipeline_execution::private_generation_path(
            &root,
            &binding.executable_sha256,
        );
        if crate::commands::pipeline_execution::binding_path_text(&generation)
            != binding.executable_path
        {
            return Err(refused(
                "the running executable is not a private generation of this worktree",
            ));
        }
        // The build commit is baked into the running executable, so the order needs no file time.
        check_rebind_order(&root, &head, build_commit()).map_err(|why| refused(&why))?;
        if handoff["coordinator"].is_null() {
            return Err(refused(
                "the success handoff holds no coordinator to prove a safe segment",
            ));
        }
        Some(ReceiptRebind {
            source: pipeline::receipt::envelope::REBIND_SOURCE_RETIRED_HANDOFF.into(),
            from_executable_path: recorded.executable_path.clone(),
            from_executable_sha256: recorded.executable_sha256.clone(),
            to_executable_path: binding.executable_path.clone(),
            to_executable_sha256: binding.executable_sha256.clone(),
        })
    };
    // Finalize commits on top of the verified head, so the head only has to stay in history.
    if cleanup_git(&root, &["merge-base", "--is-ancestor", &head, "HEAD"]).is_none() {
        return Err(archive_error("success handoff commit mismatch").into());
    }

    let identity = ArchiveIdentity::Run(run.clone());
    let archive = verify_run_archive(&root, &identity)?;
    let bytes = fs::read(&archive.path)?;
    if digest_bytes(&bytes) != archive.sha256 {
        return Err(archive_error("archive changed while it was read").into());
    }
    let selection = saved_selection(&common, &run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let items = selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let mut files = archived_scope_files(&root, scope, &bytes, items)?;

    let mut receipts = Vec::new();
    for (key, name) in [
        ("coordinator", "coordinator.json"),
        ("preflight", "preflight.receipt.md"),
        ("handback", "pipeline-handback-check.receipt.md"),
    ] {
        let sealed = &handoff[key];
        if key == "coordinator" && sealed.is_null() {
            files.remove(name);
            continue;
        }
        let body = text(&sealed["redacted"])?.into_bytes();
        if sealed["redacted_sha256"] != json!(digest_bytes(&body)) {
            return Err(archive_error(format!("success handoff {key} changed")).into());
        }
        if key != "coordinator" {
            receipts.push((
                name,
                [
                    text(&sealed["original_sha256"])?,
                    text(&sealed["redacted_sha256"])?,
                ],
            ));
        }
        files.insert(name.to_owned(), body);
    }
    let receipt = |name: &str, key: &str| -> Result<Option<String>, CaptureError> {
        let body = files
            .get(name)
            .map(|body| String::from_utf8_lossy(body))
            .unwrap_or_default();
        receipt_field(&body, key)
            .map(|value| value.map(str::to_owned))
            .map_err(CaptureError)
    };
    let preflight = files
        .get("preflight.receipt.md")
        .map(|body| String::from_utf8_lossy(body))
        .unwrap_or_default();
    let envelope = pipeline::receipt::parse_receipt_envelope(&preflight).map_err(CaptureError)?;
    let handback = "pipeline-handback-check.receipt.md";
    if envelope.binding_scope != binding.binding_scope
        || receipt("preflight.receipt.md", "run_id")?.as_deref() != Some(run.as_str())
        || receipt(handback, "decision")?.as_deref() != Some("goal-verified")
        || receipt(handback, "head")?.as_deref() != Some(head.as_str())
    {
        return Err(archive_error("success handoff receipt mismatch").into());
    }
    let coordinator_revision = handoff["coordinator_revision"].as_u64();
    let coordinator_commit = receipt(handback, "coordinator_commit")?;
    let found = ArchivedHandoff {
        sha256: digest_bytes(&archive_json(handoff)?),
        coordinator_path: envelope.coordinator_path,
        run_id: run,
        coordinator_revision,
        coordinator_commit,
        head,
        receipts,
        files,
        rebind,
    };
    if !handoff["coordinator"].is_null() {
        let stored = found.archived_coordinator()?;
        if stored.plan_scope != scope || Some(stored.revision) != coordinator_revision {
            return Err(archive_error("success handoff coordinator revision mismatch").into());
        }
        // A rebind is safe only at a new segment: no attempt, unconsumed checkpoint or pending
        // projection.
        let safe = stored.active_attempt.is_none()
            && stored
                .checkpoint
                .as_ref()
                .is_none_or(|checkpoint| checkpoint.consumed_receipt_id.is_some())
            && stored.pending_projection_id.is_none();
        if found.rebind.is_some() && !safe {
            return Err(archive_error(
                "success handoff executable binding mismatch: the pipeline did not end at a safe segment",
            )
            .into());
        }
    }
    // A coordinator that is still live must be the one that the handoff verified.
    match fs::read(directory.join("coordinator.json")) {
        Ok(live) => {
            let live: pipeline::coordinator::CoordinatorState = serde_json::from_slice(&live)
                .map_err(|error| archive_error(format!("coordinator malformed: {error}")))?;
            if Some(live.revision) != coordinator_revision
                || live
                    .accounting_run
                    .is_some_and(|accounting| accounting.run_id != found.run_id)
            {
                return Err(
                    archive_error("the coordinator advanced past the success handoff").into(),
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(found))
}

/// The entries of a verified ZIP that were selected from files below the run scope.
pub(super) fn archived_scope_files(
    root: &Path,
    scope: &str,
    bytes: &[u8],
    items: &serde_json::Map<String, Value>,
) -> Result<BTreeMap<String, Vec<u8>>, CaptureError> {
    use std::io::Read;
    let failed = |error: &dyn std::fmt::Display| archive_error(format!("ZIP read: {error}"));
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| failed(&error))?;
    let prefix = format!(".dev/pipeline/{scope}/");
    let directory = root.join(".dev").join("pipeline").join(scope);
    let mut files = BTreeMap::new();
    for (name, item) in items {
        let selected = item["origins"].as_array().into_iter().flatten();
        for origin in selected.filter(|origin| origin["recipe"]["file"].is_string()) {
            let Some(relative) = origin["source"]
                .as_str()
                .and_then(|source| source.strip_prefix(&prefix))
            else {
                continue;
            };
            let mut body = Vec::new();
            archive
                .by_name(name)
                .map_err(|error| failed(&error))?
                .read_to_end(&mut body)
                .map_err(|error| failed(&error))?;
            if files
                .insert(relative.to_owned(), body.clone())
                .is_some_and(|other| other != body)
            {
                return Err(archive_error(format!(
                    "two archived versions of {}",
                    directory.join(relative).display()
                )));
            }
        }
    }
    Ok(files)
}

/// Splits a path below `.dev/pipeline/<scope>/` of a Git worktree into the worktree, the scope
/// and the path below the scope.
pub(super) fn split_scope_path(path: &Path) -> Option<(PathBuf, String, String)> {
    let absolute = std::path::absolute(path).ok()?;
    let text = absolute.to_string_lossy().replace('\\', "/");
    let (root, below) = text.rsplit_once("/.dev/pipeline/")?;
    let (scope, name) = below.split_once('/')?;
    let root = PathBuf::from(root.strip_prefix("//?/").unwrap_or(root));
    root.join(".git")
        .exists()
        .then(|| (root, scope.to_owned(), name.to_owned()))
}
