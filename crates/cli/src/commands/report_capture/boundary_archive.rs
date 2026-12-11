use super::*;

pub(super) fn archive_writer_lock(directory: &Path) -> Result<Option<fs::File>, CaptureError> {
    check_archive_path(directory)?;
    if !directory.exists() {
        return Ok(None);
    }
    let path = directory.join(".lock");
    check_archive_path(&path)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.try_lock_exclusive()
        .map_err(|_| archive_error("active source writer"))?;
    Ok(Some(file))
}

pub(super) fn archive_operation_lock_with_timeout(
    common: &Path,
    timeout: std::time::Duration,
) -> Result<fs::File, CaptureError> {
    let path = common.join("gal/evidence/v1/.operation-lock");
    check_archive_path(&path)?;
    match wait_for_file_lock(&path, timeout, |line| eprintln!("{line}"))? {
        LockWait::Held(file) => Ok(file),
        LockWait::TimedOut(detail) => {
            Err(archive_error(format!("active operation writer: {detail}")))
        }
    }
}

pub(super) fn archive_operation_lock(common: &Path) -> Result<fs::File, CaptureError> {
    #[cfg(test)]
    let timeout = std::time::Duration::from_millis(150);
    #[cfg(not(test))]
    let timeout = std::time::Duration::from_secs(10);
    archive_operation_lock_with_timeout(common, timeout)
}

pub(super) fn read_archive_proof(common: &Path, id: &str) -> Result<ArchiveProof, CaptureError> {
    correction_digest(&json!(id))?;
    let path = archive_root(common)
        .join("proofs")
        .join(format!("{id}.json"));
    check_archive_path(&path)?;
    let bytes = fs::read(path)?;
    if digest_bytes(&bytes) != id {
        return Err(archive_error("archive proof digest mismatch"));
    }
    let proof = ArchiveProof::from_value(
        serde_json::from_slice(&bytes).map_err(|error| archive_error(error.to_string()))?,
    )?;
    if source_set_digest(proof.schema_version, &proof.archive_set)? != proof.source_set_id {
        return Err(archive_error("archive manifest mismatch"));
    }
    for source in &proof.archive_set {
        if proof.schema_version == BOUNDARY_SCHEMA && source.content.is_none() {
            continue;
        }
        if source
            .content
            .as_ref()
            .map(|content| digest_bytes(content.as_bytes()))
            != source.archived_sha256
        {
            return Err(archive_error("unreadable archive content"));
        }
    }
    Ok(proof)
}

/// The one validation of a worktree archive proof that a main closeout builds on. Archive,
/// verify, and cleanup apply the same rules.
pub(super) fn validated_prior_proof(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    id: &str,
) -> Result<ArchiveProof, CaptureError> {
    let prior = read_archive_proof(common, id)?;
    if prior.boundary != "worktree-remove" || prior.run_id != run || prior.scope != scope {
        return Err(archive_error(
            "prior proof boundary, run, or scope mismatch",
        ));
    }
    if prior.source_worktree == root {
        return Err(archive_error(
            "prior proof was not taken from a separate source worktree",
        ));
    }
    let revoked = archive_root(common)
        .join("revoked")
        .join(format!("{id}.json"));
    check_archive_path(&revoked)?;
    if revoked.exists() {
        return Err(archive_error("prior proof revoked"));
    }
    let verified = archive_root(common)
        .join("verified")
        .join(format!("{id}.json"));
    check_archive_path(&verified)?;
    if !verified.is_file() {
        return Err(archive_error("prior proof has not been verified"));
    }
    let verified: Value = serde_json::from_slice(&fs::read(verified)?)
        .map_err(|error| archive_error(error.to_string()))?;
    if verified != verified_record(id, &prior) {
        return Err(archive_error("prior proof verification does not match"));
    }
    if prior.closure_markers.is_empty() {
        return Err(archive_error("prior proof records no closure"));
    }
    for (path, digest) in &prior.closure_markers {
        if !path.starts_with(common) {
            return Err(archive_error(
                "prior proof belongs to another Git common directory",
            ));
        }
        check_archive_path(path)?;
        if digest_bytes(&fs::read(path)?) != *digest {
            return Err(archive_error("prior proof closure changed"));
        }
    }
    Ok(prior)
}

/// The record a successful verification of a proof writes.
pub(super) fn verified_record(id: &str, proof: &ArchiveProof) -> Value {
    json!({"archive_proof_id":id,"source_set_id":proof.source_set_id,
        "terminal_operation_id":proof.terminal_operation_id,"status":"verified",
        "boundary":proof.boundary,"run_id":proof.run_id,"source_worktree":proof.source_worktree})
}

/// Binds an archive of `root` to its run. A bound run keeps the local association. A root
/// without any association needs a valid worktree proof of the same run and scope.
pub(super) fn closeout_prior_proof(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    prior: Option<&str>,
) -> Result<Option<ArchiveProof>, CaptureError> {
    let receipt = root
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");
    let association = resolve_run(common, &receipt);
    let prior = prior
        .map(|id| validated_prior_proof(common, root, run, scope, id))
        .transpose()?;
    // A retired run resolves nowhere. Its terminal ZIP and handoff bind the boundary instead.
    if let Some(terminal) = boundary_terminal_archive(common, root, run, scope)? {
        let bound = match &prior {
            Some(prior) => boundary_archive_identity(common, prior)?.as_ref() == Some(&terminal),
            None => terminal["source_worktree"] == json!(root),
        };
        let free = match &association {
            RunAssociation::None => true,
            RunAssociation::Bound(bound) => bound == run,
            RunAssociation::Unknown => false,
        };
        if !bound || !free {
            return Err(archive_error("run association mismatch or unknown"));
        }
        return Ok(prior);
    }
    match association {
        RunAssociation::Bound(bound) if bound == run => Ok(prior),
        RunAssociation::None if prior.is_some() => Ok(prior),
        _ => Err(archive_error("run association mismatch or unknown")),
    }
}

/// The terminal ZIP and success handoff that every finalize boundary of a retired run reuses.
/// `None` is a run of a known old generation, which keeps its full proofs. A retired run that
/// misses its ZIP or handoff is an error.
///
/// For finalize paths only. It reads the handoff with the finalize reader, so it accepts a
/// handoff that a newer private generation verifies through a rebind. A caller outside finalize
/// must not use it, and must read the handoff strictly instead.
pub(super) fn boundary_terminal_archive(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<Option<Value>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let selection = saved_selection(common, run)?;
    let Some(terminal) = retired_record(&store, run)? else {
        // Only an ended run has a selection, so its terminal record was removed.
        return match selection {
            Some(_) => Err(archive_error("the success handoff is missing")),
            None => Ok(None),
        };
    };
    let terminal = terminal.content;
    let handoff = &terminal["handoff"];
    if terminal["outcome"] != "goal-verified" || !handoff.is_object() {
        return Err(archive_error("the retired run has no success handoff"));
    }
    if [&terminal, handoff]
        .iter()
        .any(|content| content["run_id"] != run || content["plan_scope"] != scope)
    {
        return Err(archive_error("success handoff scope or run mismatch"));
    }
    let selection =
        selection.ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    if selection["identity"] != json!({"kind":"run","id":run})
        || selection["source_worktree"] != terminal["source_worktree"]
    {
        return Err(archive_error("archive identity mismatch"));
    }
    let name = run_archive_file_name(&selection)?;
    let path = primary_checkout_root(root, common)?
        .join(".dev/reports/evidences")
        .join(&name);
    check_archive_path(&path)?;
    let bytes = fs::read(&path).map_err(|error| {
        archive_error(format!("archive unavailable: {}: {error}", path.display()))
    })?;
    check_run_archive_bytes(&bytes, &selection)?;
    // The source worktree still exists, so the whole handoff verifies against it.
    if terminal["source_worktree"] == json!(root)
        && read_archived_handoff_for_finalize(root, scope)?.is_none_or(|found| found.run_id != run)
    {
        return Err(archive_error(
            "success handoff does not answer for this run",
        ));
    }
    Ok(Some(json!({"name":name,"sha256":digest_bytes(&bytes),
        "handoff_sha256":digest_bytes(&archive_json(handoff)?),
        "source_worktree":terminal["source_worktree"]})))
}

/// The terminal ZIP identity that a boundary proof saved. A full proof saved none.
pub(super) fn boundary_archive_identity(
    common: &Path,
    proof: &ArchiveProof,
) -> Result<Option<Value>, CaptureError> {
    if proof.schema_version != BOUNDARY_SCHEMA {
        return Ok(None);
    }
    let entry = boundary_entry(&proof.source_worktree, &proof.run_id, &proof.boundary)?;
    match EvidenceStore::open(common)?.read(&entry, BOUNDARY_ARCHIVE_EVENT) {
        Ok(record) => Ok(Some(record.content)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The retired run whose finalize gate runs at this worktree, through its verified handoff.
pub(crate) fn retired_finalize_run(repo: &Path, prompt: &Path) -> Result<Option<String>, String> {
    let scope = crate::commands::run_state::plan_input::resolve_scope(prompt)?;
    read_archived_handoff_for_finalize(repo, &scope)
        .map(|found| found.map(|handoff| handoff.run_id))
        .map_err(|error| error.to_string())
}

/// Admits finalize accounting for a retired run only through its verified success handoff.
pub(super) fn admit_retired_finalize(
    common: &Path,
    input: &BeginInput,
    run: &str,
) -> Result<(), CaptureError> {
    let root = input.worktree.canonicalize()?;
    let common = common.canonicalize()?;
    let terminal = retired_record(&EvidenceStore::open(&common)?, run)?
        .ok_or_else(|| archive_error("this execution has no terminal record"))?;
    let scope = terminal.content["plan_scope"]
        .as_str()
        .ok_or_else(|| archive_error("malformed terminal record"))?;
    if input
        .plan_scope
        .as_deref()
        .is_some_and(|other| other != scope)
    {
        return Err(archive_error("success handoff scope or run mismatch"));
    }
    boundary_terminal_archive(&common, &root, run, scope).map(drop)
}

/// The evidence entry that keeps what one boundary preserves. It is never an archive source.
pub(super) fn boundary_entry(
    root: &Path,
    run: &str,
    boundary: &str,
) -> Result<String, CaptureError> {
    let digest = digest_bytes(&archive_json(&json!([root, run, boundary]))?);
    Ok(format!("boundary-{}", &digest[..24]))
}

pub(super) fn boundary_body_id(source: &ArchivedSource) -> Result<String, CaptureError> {
    let identity = json!([source.class.label(), source.path, source.original_sha256]);
    Ok(format!(
        "body-{}",
        &digest_bytes(&archive_json(&identity)?)[..32]
    ))
}

/// Saves one boundary record once. An existing record must hold the same content.
pub(super) fn publish_boundary_record(
    common: &Path,
    entry: &str,
    id: &str,
    kind: &str,
    content: Value,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    match store.read(entry, id) {
        Ok(existing) if existing.content == content => Ok(()),
        Ok(_) => Err(archive_error("a different boundary record already exists")),
        Err(StoreError::NotFound(_)) => {
            let operation = format!("op-{}", &digest_bytes(entry.as_bytes())[..16]);
            store.publish(&event(entry, &operation, id, "closeout", kind, content))?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Before the worktree goes, keeps a read-only copy of the executable that the success handoff of
/// `run` is bound to, when that executable lives in the worktree. Evidence bound to it stays
/// verifiable after the removal.
pub(super) fn retain_bound_executable(
    common: &Path,
    root: &Path,
    run: &str,
) -> Result<(), CaptureError> {
    let terminal = retired_record(&EvidenceStore::open(common)?, run)?
        .ok_or_else(|| archive_error("this execution has no terminal record"))?;
    let handoff = &terminal.content["handoff"];
    let (Some(path), Some(sha256)) = (
        handoff["executable_path"].as_str(),
        handoff["executable_sha256"].as_str(),
    ) else {
        return Err(archive_error("malformed success handoff"));
    };
    let path = Path::new(path);
    if !vanishing_source(common, root, path) {
        return Ok(());
    }
    crate::commands::pipeline_execution::retain_executable(common, path, sha256)
        .map(drop)
        .map_err(|error| archive_error(format!("bound executable not retained: {error}")))
}

/// Whether removing the worktree or its runtime records would lose the file at `path`.
pub(super) fn vanishing_source(common: &Path, root: &Path, path: &Path) -> bool {
    let path = comparable_path(path);
    path.starts_with(comparable_path(root)) && !path.starts_with(comparable_path(common))
}

/// Digests of the bytes that the terminal ZIP of a run holds.
pub(super) fn terminal_zip_digests(
    common: &Path,
    run: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    let selection = saved_selection(common, run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    Ok(selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?
        .values()
        .filter_map(|item| item["sha256"].as_str().map(str::to_owned))
        .collect())
}

/// Saves every vanishing body that the terminal ZIP does not hold, then drops the contents from
/// the items.
pub(super) fn keep_later_bodies(
    common: &Path,
    root: &Path,
    run: &str,
    boundary: &str,
    sources: Vec<ArchivedSource>,
) -> Result<Vec<ArchivedSource>, CaptureError> {
    let zipped = terminal_zip_digests(common, run)?;
    let entry = boundary_entry(root, run, boundary)?;
    sources
        .into_iter()
        .map(|mut source| {
            if source.class == SourceClass::Link {
                return Ok(source);
            }
            let content = source.content.take();
            let later = source
                .archived_sha256
                .as_ref()
                .is_some_and(|digest| !zipped.contains(digest));
            if let Some(content) = content.filter(|_| later) {
                if vanishing_source(common, root, &source.path) {
                    publish_boundary_record(
                        common,
                        &entry,
                        &boundary_body_id(&source)?,
                        "boundary-body",
                        json!({"run_id":run,"boundary":boundary,"path":source.path,
                            "original_sha256":source.original_sha256,
                            "original_length":source.original_length,
                            "archived_sha256":source.archived_sha256,"content":content}),
                    )?;
                }
            }
            Ok(source)
        })
        .collect()
}

/// Before a deletion, every vanishing item of a boundary proof and of its prior proof must be in
/// the terminal ZIP or in a saved body of the same run, path and digest.
pub(super) fn verify_later_bodies(
    common: &Path,
    proof: &ArchiveProof,
    prior: Option<&ArchiveProof>,
) -> Result<(), CaptureError> {
    if proof.schema_version != BOUNDARY_SCHEMA {
        return Ok(());
    }
    let zipped = terminal_zip_digests(common, &proof.run_id)?;
    let store = EvidenceStore::open(common)?;
    for owner in std::iter::once(proof).chain(prior) {
        let entry = boundary_entry(&owner.source_worktree, &owner.run_id, &owner.boundary)?;
        for source in &owner.archive_set {
            let Some(digest) = source.archived_sha256.as_deref() else {
                continue;
            };
            if source.class == SourceClass::Link
                || zipped.contains(digest)
                || !vanishing_source(common, &owner.source_worktree, &source.path)
            {
                continue;
            }
            let saved = store
                .read(&entry, &boundary_body_id(source)?)
                .map_err(|error| {
                    archive_error(format!(
                        "saved body unavailable: {}: {error}",
                        source.path.display()
                    ))
                })?;
            if saved.content_hash != digest_bytes(&archive_json(&saved.content)?)
                || saved.content["run_id"] != proof.run_id.as_str()
                || saved.content["path"] != json!(source.path)
                || saved.content["content"]
                    .as_str()
                    .is_none_or(|content| digest_bytes(content.as_bytes()) != digest)
            {
                return Err(archive_error(format!(
                    "saved body differs: {}",
                    source.path.display()
                )));
            }
        }
    }
    Ok(())
}
