use super::*;

/// Refuses cleanup of a scope while an operation of the run named by its preflight receipt has
/// no end or interrupted record, or when the store cannot be read for a known run. A scope with
/// no preflight receipt or no run id is left to the other cleanup checks. The message names each
/// open operation and the command that ends it.
pub(crate) fn refuse_open_operations_cleanup(
    common: &Path,
    receipt: &Path,
) -> Result<(), CaptureError> {
    let text = match fs::read_to_string(receipt) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let Some(run) = receipt_field(&text, "run_id").map_err(CaptureError)? else {
        return Ok(());
    };
    if run.is_empty() {
        return Ok(());
    }
    let open = open_operations_of_run(common, run)
        .map_err(|error| CaptureError(format!("cannot read the evidence store: {error}")))?;
    if open.is_empty() {
        return Ok(());
    }
    let commands: Vec<String> = open
        .iter()
        .map(|operation| {
            format!("gal usage end --operation {operation} --status stopped --reason <code>")
        })
        .collect();
    Err(CaptureError(format!(
        "run {run} has an operation with no end record: {}. End each one with: {}",
        open.join(", "),
        commands.join("; ")
    )))
}

/// Operations of `run` with no `operation-end` and no `operation-interrupted` record, sorted.
fn open_operations_of_run(common: &Path, run: &str) -> Result<Vec<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let directories = match fs::read_dir(common.join("gal/evidence/v1")) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut open = BTreeSet::new();
    for directory in directories {
        let directory = directory?;
        let name = directory.file_name().to_string_lossy().into_owned();
        if !name.starts_with("entry-") || !directory.file_type()?.is_dir() {
            continue;
        }
        let records = entries(&store, &name)?;
        for begin in records.iter().filter(|record| {
            record.source_kind == "operation-begin"
                && record.content["run_id"].as_str() == Some(run)
        }) {
            let ended = records.iter().any(|other| {
                other.operation_id == begin.operation_id
                    && matches!(
                        other.source_kind.as_str(),
                        "operation-end" | "operation-interrupted"
                    )
            });
            if !ended {
                open.insert(begin.operation_id.clone());
            }
        }
    }
    Ok(open.into_iter().collect())
}

/// Refuses cleanup without an archive proof when the common store shows that this scope was
/// archived, or when that cannot be read.
pub(crate) fn refuse_proofless_cleanup(common: &Path, scope: &str) -> Result<(), CaptureError> {
    let archive = archive_root(&common.canonicalize()?);
    for (directory, proofs) in [("proofs", true), ("closures", false)] {
        let directory = archive.join(directory);
        check_archive_path(&directory)?;
        let files = match fs::read_dir(directory) {
            Ok(files) => files,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for file in files {
            let path = file?.path();
            check_archive_path(&path)?;
            let (found, boundary) = if proofs {
                let id = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .ok_or_else(|| archive_error("unreadable archive store"))?;
                let proof = read_archive_proof(common, id)?;
                (proof.scope, Some(proof.boundary))
            } else {
                let value: Value = serde_json::from_slice(&fs::read(&path)?)
                    .map_err(|error| archive_error(error.to_string()))?;
                let found = value["scope"]
                    .as_str()
                    .ok_or_else(|| archive_error("unreadable archive store"))?;
                (found.to_owned(), None)
            };
            if found == scope && boundary.is_none_or(|boundary| boundary == "worktree-remove") {
                return Err(archive_error(
                    "this scope has an archive, so cleanup requires an archive proof",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn archive_sources(request: &ArchiveRequest) -> Result<Value, CaptureError> {
    let (common, root) = archive_context(request)?;
    let target = root.join(
        request
            .target
            .as_ref()
            .ok_or_else(|| archive_error("missing archive target"))?,
    );
    check_archive_path(&target)?;
    let target = target.canonicalize()?;
    if target.parent() != Some(root.join(".dev/plans").as_path()) {
        return Err(archive_error("archive target must be a plan or prompt"));
    }
    let scope =
        crate::commands::run_state::plan_input::resolve_scope(&target).map_err(archive_error)?;
    if target.file_name().is_none_or(|name| {
        name != format!("{scope}.md").as_str() && name != format!("{scope}.prompt.md").as_str()
    }) {
        return Err(archive_error(
            "archive target filename does not match its scope",
        ));
    }
    let _lock = archive_operation_lock(&common)?;
    if request.prior_proof.is_some() && request.boundary != "pipeline-clean" {
        return Err(archive_error("prior proof boundary mismatch"));
    }
    let prior = closeout_prior_proof(
        &common,
        &root,
        &request.run,
        &scope,
        request.prior_proof.as_deref(),
    )?;
    let terminal = boundary_terminal_archive(&common, &root, &request.run, &scope)?;
    if terminal.is_some() && request.boundary == "worktree-remove" {
        retain_bound_executable(&common, &root, &request.run)?;
    }
    let selected = archive_evidence_entries(&common, &root, &request.run, &scope)?;
    archive_writers_stopped(&common, &selected, &root, &scope)?;
    drop(archive_writer_lock(
        &common.join("gal/usage/v1").join(&request.run),
    )?);
    let mut markers = BTreeSet::new();
    // Finalize still accounts to a retired run between its boundaries, so only a run of a known
    // old generation closes its evidence and usage here.
    if terminal.is_none() {
        for entry in &selected {
            markers.insert(close_evidence_entry(&common, entry)?);
        }
        pipeline::usage::UsageStore::open(&common)?.close_run(&request.run)?;
        markers.insert(
            common
                .join("gal/usage/v1")
                .join(&request.run)
                .join(".closed"),
        );
    }
    let schema = if terminal.is_some() {
        BOUNDARY_SCHEMA
    } else {
        ARCHIVE_SCHEMA
    };
    let closure = archive_root(&common).join("closures").join(format!(
        "{}.json",
        digest_bytes(&archive_json(&json!([root, request.run, scope]))?)
    ));
    let boundary = closure_boundary_to_record(&common, &closure, &request.boundary)?;
    archive_replace(
        &closure,
        &archive_json(
            &json!({"source_worktree":root,"run_id":request.run,"scope":scope,"boundary":boundary,"generation":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string()}),
        )?,
    )?;
    markers.insert(closure);
    let closure_markers = markers
        .into_iter()
        .map(|path| Ok((path.clone(), digest_bytes(&fs::read(path)?))))
        .collect::<Result<BTreeMap<_, _>, CaptureError>>()?;
    let collected = archive_source_files(
        &common,
        &root,
        &request.run,
        &scope,
        &selected,
        ARCHIVE_SCHEMA,
        prior.as_ref(),
    )?;
    let mut sources = read_archive_sources(&collected)?;
    let source_set_id = source_set_digest(schema, &sources)?;
    if let Some(terminal) = terminal {
        publish_boundary_record(
            &common,
            &boundary_entry(&root, &request.run, &request.boundary)?,
            BOUNDARY_ARCHIVE_EVENT,
            BOUNDARY_ARCHIVE_EVENT,
            terminal,
        )?;
        sources = keep_later_bodies(&common, &root, &request.run, &request.boundary, sources)?;
    }
    let files = collected.files;
    let to_delete_set = files
        .iter()
        .filter(|path| match request.boundary.as_str() {
            "worktree-remove" => path.starts_with(&root) && !path.starts_with(&common),
            _ => {
                path.starts_with(root.join(".dev/pipeline").join(&scope))
                    || **path == root.join(".dev/plans").join(format!("{scope}.md"))
                    || **path == root.join(".dev/plans").join(format!("{scope}.prompt.md"))
            }
        })
        .cloned()
        .collect();
    let terminal_operation_id = format!(
        "archive-{}",
        &digest_bytes(&archive_json(&json!([
            source_set_id,
            request.boundary,
            now()
        ]))?)[..24]
    );
    let git_version = std::process::Command::new("git")
        .arg("--version")
        .output()?;
    if !git_version.status.success() {
        return Err(archive_error("Git version unavailable"));
    }
    let proof = ArchiveProof { schema_version: schema, run_id: request.run.clone(), source_worktree: root.clone(), boundary: request.boundary.clone(), plan: target, scope, source_set_id: source_set_id.clone(), terminal_operation_id, prior_proof: request.prior_proof.clone(), redaction_rule_version: "archive-redaction-v1".into(), redaction_scope: "all source contents; credentials, authorization headers, known secret environment values; original SHA-256 retained".into(), closure_markers, archive_set: sources, to_delete_set, collector_versions: json!({"gal":env!("CARGO_PKG_VERSION"),"git":String::from_utf8_lossy(&git_version.stdout).trim()}) };
    let bytes = archive_json(&proof.to_value())?;
    let id = digest_bytes(&bytes);
    let path = archive_root(&common)
        .join("proofs")
        .join(format!("{id}.json"));
    archive_write(&path, &bytes)?;
    read_archive_proof(&common, &id)?;
    let reread = read_archive_sources(&archive_source_files(
        &common,
        &root,
        &request.run,
        &proof.scope,
        &selected,
        ARCHIVE_SCHEMA,
        prior.as_ref(),
    )?)?;
    if source_set_digest(schema, &reread)? != source_set_id {
        return Err(archive_error("source changed during archive"));
    }
    archive_write(
        &archive_root(&common)
            .join("closeout")
            .join(format!("{id}.json")),
        &archive_json(
            &json!({"archive_proof_id":id,"source_set_id":source_set_id,"run_id":request.run,"source_worktree":root,"boundary":request.boundary,"terminal_operation_id":proof.terminal_operation_id,"status":"awaiting-verification"}),
        )?,
    )?;
    Ok(json!({"archive_proof_id":id,"source_set_id":source_set_id}))
}

pub(crate) fn verify_archive(request: &ArchiveRequest) -> Result<Value, CaptureError> {
    let (common, root) = archive_context(request)?;
    let _lock = archive_operation_lock(&common)?;
    let id = request
        .proof
        .as_deref()
        .ok_or_else(|| archive_error("missing archive proof"))?;
    let proof = read_archive_proof(&common, id)?;
    if proof.run_id != request.run
        || proof.source_worktree != root
        || proof.boundary != request.boundary
        || request.source_set.as_deref() != Some(&proof.source_set_id)
    {
        return Err(archive_error(
            "archive run, worktree, boundary, or source set mismatch",
        ));
    }
    let revoked = archive_root(&common)
        .join("revoked")
        .join(format!("{id}.json"));
    check_archive_path(&revoked)?;
    if revoked.exists() {
        return Err(archive_error(
            "archive proof revoked; re-archive before deletion",
        ));
    }
    let closeout_path = archive_root(&common)
        .join("closeout")
        .join(format!("{id}.json"));
    check_archive_path(&closeout_path)?;
    let closeout: Value = serde_json::from_slice(&fs::read(closeout_path)?)
        .map_err(|error| archive_error(error.to_string()))?;
    if closeout["archive_proof_id"] != id || closeout["source_set_id"] != proof.source_set_id {
        return Err(archive_error("archive closeout record mismatch"));
    }
    let validation = (|| -> Result<(), CaptureError> {
        for (path, digest) in &proof.closure_markers {
            check_archive_path(path)?;
            if digest_bytes(&fs::read(path)?) != *digest {
                return Err(archive_error("source reopened: archive closure revoked"));
            }
        }
        let prior = closeout_prior_proof(
            &common,
            &root,
            &request.run,
            &proof.scope,
            proof.prior_proof.as_deref(),
        )?;
        let selected = archive_evidence_entries(&common, &root, &request.run, &proof.scope)?;
        let mut writer_locks = Vec::new();
        writer_locks.push(archive_writer_lock(
            &common.join("gal/usage/v1").join(&request.run),
        )?);
        for entry in &selected {
            writer_locks.push(archive_writer_lock(
                &common.join("gal/evidence/v1").join(entry),
            )?);
        }
        archive_writers_stopped(&common, &selected, &root, &proof.scope)?;
        let current = read_archive_sources(&archive_source_files(
            &common,
            &root,
            &request.run,
            &proof.scope,
            &selected,
            proof.schema_version,
            prior.as_ref(),
        )?)?;
        if original_identities(&current) != original_identities(&proof.archive_set) {
            return Err(archive_error("archive source set or digest changed"));
        }
        verify_later_bodies(&common, &proof, prior.as_ref())
    })();
    if let Err(error) = validation {
        archive_write(
            &revoked,
            &archive_json(
                &json!({"archive_proof_id":id,"reason":archive_redact(&error.to_string())}),
            )?,
        )?;
        return Err(error);
    }
    let output = verified_record(id, &proof);
    let path = archive_root(&common)
        .join("verified")
        .join(format!("{id}.json"));
    if !path.exists() {
        archive_write(&path, &archive_json(&output)?)?;
    }
    if proof.schema_version == BOUNDARY_SCHEMA {
        publish_boundary_record(
            &common,
            &boundary_entry(&root, &proof.run_id, &proof.boundary)?,
            &format!("verified-{}", &id[..24]),
            "boundary-verified",
            output.clone(),
        )?;
    }
    Ok(output)
}
pub(crate) struct CleanupOutcome {
    pub operation_id: Option<String>,
    pub result: Result<&'static str, CaptureError>,
}

pub(super) fn cleanup_git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    crate::commands::support::git::keep_successful(crate::commands::support::git::run_git_in(
        root, args,
    ))
    .map(|output| output.stdout)
}

pub(super) fn cleanup_revision(root: &Path, revision: &str) -> Option<String> {
    let bytes = cleanup_git(
        root,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    let value = std::str::from_utf8(&bytes).ok()?.trim();
    (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_owned())
}

pub(super) fn cleanup_state_change_is_safe(
    root: &Path,
    before: &str,
    after: &str,
    scope: &str,
    base: &str,
) -> Option<()> {
    use crate::commands::state_merge::{
        enforce_recent_closeouts_invariants, parse_keyed_table, split_sections, SectionKind,
    };
    if before == after {
        return Some(());
    }
    let before = split_sections(before).ok()?;
    let after = split_sections(after).ok()?;
    if before.len() != after.len() {
        return None;
    }
    for (before, after) in before.iter().zip(&after) {
        if before.kind != after.kind || before.heading != after.heading {
            return None;
        }
        if before.body == after.body {
            continue;
        }
        if !matches!(
            before.kind,
            SectionKind::ActivePlans | SectionKind::RecentCloseouts
        ) {
            return None;
        }
        let original = parse_keyed_table(before.kind, &before.body).ok()?;
        let current = parse_keyed_table(after.kind, &after.body).ok()?;
        if original.prefix != current.prefix || original.suffix != current.suffix {
            return None;
        }
        let mut rows = original.rows.clone();
        if before.kind == SectionKind::ActivePlans {
            rows.retain(|row| {
                ![
                    format!("`.dev/plans/{scope}.md`"),
                    format!("`.dev/plans/{scope}.prompt.md`"),
                ]
                .contains(&row.key)
            });
            if original.rows.len().checked_sub(rows.len()) != Some(1) {
                return None;
            }
        } else {
            let added = current.rows.first()?;
            let name = added.cells[1].trim_matches('`');
            if !(name == scope || name.ends_with(&format!("({scope})")))
                || added.cells[3] != "ABSORBED"
            {
                return None;
            }
            let landing = added.cells[2].trim_matches('`');
            if cleanup_revision(root, landing).as_deref() != Some(landing)
                || cleanup_git(root, &["merge-base", "--is-ancestor", landing, base]).is_none()
            {
                return None;
            }
            rows.retain(|row| row.key != added.key);
            rows.insert(0, added.clone());
            rows = enforce_recent_closeouts_invariants(rows, 0).ok()?;
        }
        let rendered = format!(
            "{}{}{}",
            original.prefix,
            rows.iter()
                .map(|row| format!("| {} |\n", row.cells.join(" | ")))
                .collect::<String>(),
            original.suffix
        );
        if rendered != after.body {
            return None;
        }
    }
    Some(())
}

pub(super) fn reconstruct_cleanup_range(
    root: &Path,
    proof: &ArchiveProof,
    base: &str,
    end: &str,
) -> Option<Value> {
    if cleanup_revision(root, base).as_deref() != Some(base)
        || cleanup_revision(root, end).as_deref() != Some(end)
    {
        return None;
    }
    let parents = cleanup_git(root, &["rev-list", "--parents", "-n", "1", end])?;
    let parents = std::str::from_utf8(&parents)
        .ok()?
        .split_whitespace()
        .collect::<Vec<_>>();
    if parents != [end, base] {
        return None;
    }
    let paths = [
        format!(".dev/plans/{}.md", proof.scope),
        format!(".dev/plans/{}.prompt.md", proof.scope),
    ];
    let raw = cleanup_git(
        root,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "-M",
            "-C",
            base,
            end,
            "--",
        ],
    )?;
    if !crate::commands::support::git::raw_diff_is_safe(&raw, |path| {
        paths.iter().any(|plan| plan == path) || path == ".dev/state.md"
    }) {
        return None;
    }
    for path in &paths {
        let archived = proof.archive_set.iter().find(|source| {
            source.class == SourceClass::Live && source.path == proof.source_worktree.join(path)
        })?;
        let bytes = cleanup_git(root, &["show", &format!("{base}:{path}")])?;
        if archived.original_sha256.as_deref() != Some(&digest_bytes(&bytes))
            || archived.original_length != bytes.len()
            || !cleanup_git(root, &["ls-tree", "-z", end, "--", path])?.is_empty()
        {
            return None;
        }
    }
    let before = cleanup_git(root, &["show", &format!("{base}:.dev/state.md")]);
    let after = cleanup_git(root, &["show", &format!("{end}:.dev/state.md")]);
    let state_sha256 = match (before, after) {
        (None, None) => Value::Null,
        (Some(before), Some(after)) => {
            let before_text = std::str::from_utf8(&before).ok()?;
            let after_text = std::str::from_utf8(&after).ok()?;
            cleanup_state_change_is_safe(root, before_text, after_text, &proof.scope, base)?;
            json!({"before":digest_bytes(&before),"after":digest_bytes(&after)})
        }
        _ => return None,
    };
    Some(
        json!({"archive_source_set_id":proof.source_set_id,"plan_scope":proof.scope,
        "plan_paths":paths,"base":base,"head":end,"state_sha256":state_sha256}),
    )
}

pub(super) fn cleanup_range_binding(root: &Path, proof: &ArchiveProof) -> Option<Value> {
    if cleanup_git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])? != b"main\n" {
        return None;
    }
    let end = cleanup_revision(root, "HEAD")?;
    let base = cleanup_revision(root, "HEAD^")?;
    reconstruct_cleanup_range(root, proof, &base, &end)
}

pub(crate) fn verified_cleanup_diff(root: &Path, base: &str, end: &str) -> bool {
    let verify = || -> Option<()> {
        let common = pipeline::support::git_dir::git_common_dir_in(root).ok()?;
        let directory = archive_root(&common).join("closeout");
        check_archive_path(&directory).ok()?;
        for entry in fs::read_dir(directory).ok()? {
            let path = entry.ok()?.path();
            check_archive_path(&path).ok()?;
            let value: Value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            let binding = &value["verification_close_range"];
            if value["status"] != "completed"
                || value["cleanup_result"] != "removed"
                || binding["base"] != base
                || binding["head"] != end
            {
                continue;
            }
            let id = value["archive_proof_id"].as_str()?;
            let proof = read_archive_proof(&common, id).ok()?;
            if value["source_set_id"] != proof.source_set_id
                || value["run_id"] != proof.run_id
                || proof.boundary != "pipeline-clean"
                || archive_root(&common)
                    .join("revoked")
                    .join(format!("{id}.json"))
                    .exists()
                || reconstruct_cleanup_range(root, &proof, base, end).as_ref() != Some(binding)
            {
                continue;
            }
            let operation = value["terminal_operation_id"].as_str()?;
            let terminal_path = archive_root(&common)
                .join("operations")
                .join(format!("{operation}.json"));
            check_archive_path(&terminal_path).ok()?;
            let terminal: Value = serde_json::from_slice(&fs::read(terminal_path).ok()?).ok()?;
            if terminal["source_kind"] == "operation-end"
                && terminal["status"] == "completed"
                && terminal["archive_proof_id"] == id
                && terminal["verification_close_range"] == *binding
            {
                return Some(());
            }
        }
        None
    };
    verify().is_some()
}

pub(super) fn validate_cleanup_archive(
    common: &Path,
    root: &Path,
    scope: &str,
    run: &str,
    id: &str,
    proof: &ArchiveProof,
) -> Result<Vec<Option<fs::File>>, CaptureError> {
    if proof.run_id != run
        || proof.source_worktree != root
        || proof.scope != scope
        || proof.boundary != "pipeline-clean"
    {
        return Err(archive_error(
            "main archive run, worktree, scope, or boundary mismatch",
        ));
    }
    let revoked = archive_root(common)
        .join("revoked")
        .join(format!("{id}.json"));
    check_archive_path(&revoked)?;
    if revoked.exists() {
        return Err(archive_error(
            "archive proof revoked; re-archive before deletion",
        ));
    }
    let verified = archive_root(common)
        .join("verified")
        .join(format!("{id}.json"));
    check_archive_path(&verified)?;
    let verified: Value = serde_json::from_slice(&fs::read(verified)?)
        .map_err(|error| archive_error(error.to_string()))?;
    if verified != verified_record(id, proof) {
        return Err(archive_error("main archive has no matching verification"));
    }
    for (path, digest) in &proof.closure_markers {
        check_archive_path(path)?;
        if digest_bytes(&fs::read(path)?) != *digest {
            return Err(archive_error("source reopened: archive closure revoked"));
        }
    }
    let prior = closeout_prior_proof(common, root, run, scope, proof.prior_proof.as_deref())?;
    verify_later_bodies(common, proof, prior.as_ref())?;
    let selected = archive_evidence_entries(common, root, run, scope)?;
    let mut writer_locks = vec![archive_writer_lock(&common.join("gal/usage/v1").join(run))?];
    for entry in &selected {
        writer_locks.push(archive_writer_lock(
            &common.join("gal/evidence/v1").join(entry),
        )?);
    }
    archive_writers_stopped(common, &selected, root, scope)?;
    let plans = BTreeSet::from([
        root.join(".dev/plans").join(format!("{scope}.md")),
        root.join(".dev/plans").join(format!("{scope}.prompt.md")),
    ]);
    let runtime = root.join(".dev/pipeline").join(scope);
    let expected: BTreeSet<_> = proof
        .archive_set
        .iter()
        .map(|source| source.path.clone())
        .collect();
    let mut current = archive_primary_files(common, root, run, scope, &selected)?;
    current.extend(expected.iter().cloned());
    if current != expected {
        return Err(archive_error("unarchived files in cleanup source set"));
    }
    if !plans.contains(&proof.plan)
        || !proof.archive_set.iter().any(|source| {
            source.class == SourceClass::Live
                && source.path == proof.plan
                && holds_source(proof, source)
        })
        || proof.to_delete_set
            != expected
                .iter()
                .filter(|path| path.starts_with(&runtime) || plans.contains(*path))
                .cloned()
                .collect()
    {
        return Err(archive_error(
            "deleted plan or cleanup set is not fully archived",
        ));
    }
    // Earlier versions are proven by the records that name them, which are live items here.
    for source in proof
        .archive_set
        .iter()
        .filter(|source| source.class != SourceClass::Historical)
    {
        if source.class == SourceClass::Link {
            // The node is compared by its descriptor. Its target is never read.
            if let Some(parent) = source.path.parent() {
                check_archive_path(parent)?;
            }
            let node = read_link_node(&source.path)?;
            if source.original_sha256.as_deref() != Some(&node.original_digest())
                || source.original_length != node.target_bytes().len()
            {
                return Err(archive_error("archive source set or digest changed"));
            }
            continue;
        }
        // A path of the removed source worktree is proven by the validated prior proof.
        if let Some(prior) = prior
            .as_ref()
            .filter(|prior| removed_source_path(prior, &source.path))
        {
            if !prior.archive_set.iter().any(|earlier| earlier == source) {
                return Err(archive_error("archive source differs from the prior proof"));
            }
            continue;
        }
        check_archive_path(&source.path)?;
        let bytes = match fs::read(&source.path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if bytes.is_none() && plans.contains(&source.path) {
            continue;
        }
        if bytes.as_ref().map(|bytes| digest_bytes(bytes)) != source.original_sha256
            || bytes.as_ref().map_or(0, Vec::len) != source.original_length
        {
            return Err(archive_error("archive source set or digest changed"));
        }
    }
    Ok(writer_locks)
}

pub(crate) fn consume_cleanup_archive<F>(
    common: &Path,
    root: &Path,
    scope: &str,
    run: &str,
    id: &str,
    cleanup: F,
) -> CleanupOutcome
where
    F: FnOnce() -> Result<&'static str, String>,
{
    let mut operation_id = None;
    let result = (|| -> Result<&'static str, CaptureError> {
        let common = common.canonicalize()?;
        let root = root.canonicalize()?;
        let operation = format!(
            "cleanup-{}",
            &digest_bytes(&archive_json(&json!([
                root,
                scope,
                run,
                id,
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
                    .to_string()
            ]))?)[..24]
        );
        let path = archive_root(&common)
            .join("operations")
            .join(format!("{operation}.json"));
        let mut record = json!({"schema_version":1,"operation_id":operation,
            "terminal_operation_id":operation,"source_kind":"operation-begin","phase":"closeout",
            "archive_proof_id":id,"run_id":run,"source_worktree":root,"scope":scope,
            "boundary":"pipeline-clean","status":"started"});
        archive_write(&path, &archive_json(&record)?)?;
        operation_id = Some(operation.clone());
        let result = (|| -> Result<&'static str, CaptureError> {
            let _lock = archive_operation_lock(&common)?;
            let mut closeout = None;
            let result = (|| -> Result<&'static str, CaptureError> {
                let proof = read_archive_proof(&common, id)?;
                if proof.run_id == run
                    && proof.source_worktree == root
                    && proof.scope == scope
                    && proof.boundary == "pipeline-clean"
                {
                    let closeout_path = archive_root(&common)
                        .join("closeout")
                        .join(format!("{id}.json"));
                    check_archive_path(&closeout_path)?;
                    let mut value: Value = serde_json::from_slice(&fs::read(&closeout_path)?)
                        .map_err(|error| archive_error(error.to_string()))?;
                    if value["archive_proof_id"] != id
                        || value["source_set_id"] != proof.source_set_id
                    {
                        return Err(archive_error("archive closeout record mismatch"));
                    }
                    value["terminal_operation_id"] = json!(operation);
                    value["status"] = json!("cleanup-started");
                    archive_replace(&closeout_path, &archive_json(&value)?)?;
                    closeout = Some((closeout_path, value));
                }
                let _writer_locks = match validate_cleanup_archive(
                    &common, &root, scope, run, id, &proof,
                ) {
                    Ok(locks) => locks,
                    Err(error) => {
                        if closeout.is_some() {
                            let revoked = archive_root(&common)
                                .join("revoked")
                                .join(format!("{id}.json"));
                            check_archive_path(&revoked)?;
                            if !revoked.exists() {
                                archive_write(
                                    &revoked,
                                    &archive_json(
                                        &json!({"archive_proof_id":id,"reason":archive_redact(&error.to_string())}),
                                    )?,
                                )?;
                            }
                        }
                        return Err(error);
                    }
                };
                if let Some(binding) = cleanup_range_binding(&root, &proof) {
                    record["verification_close_range"] = binding.clone();
                    if let Some((_, value)) = closeout.as_mut() {
                        value["verification_close_range"] = binding;
                    }
                }
                if proof.schema_version == BOUNDARY_SCHEMA {
                    // The cleanup operation is saved before the first deletion.
                    publish_boundary_record(
                        &common,
                        &boundary_entry(&root, run, &proof.boundary)?,
                        &operation,
                        "boundary-cleanup",
                        record.clone(),
                    )?;
                }
                cleanup().map_err(archive_error)
            })();
            record["source_kind"] = json!("operation-end");
            record["status"] = json!(if result.is_ok() {
                "completed"
            } else {
                "refused"
            });
            record["cleanup_result"] = json!(match &result {
                Ok(value) => *value,
                Err(_) => "refused",
            });
            record["reason"] = result
                .as_ref()
                .err()
                .map(|error| json!(archive_redact(&error.to_string())))
                .unwrap_or(Value::Null);
            archive_replace(&path, &archive_json(&record)?)?;
            if let Some((path, mut value)) = closeout.take() {
                value["terminal_operation_id"] = json!(operation);
                value["status"] = record["status"].clone();
                value["cleanup_result"] = record["cleanup_result"].clone();
                value["reason"] = record["reason"].clone();
                archive_replace(&path, &archive_json(&value)?)?;
            }
            result
        })();
        if let Some(error) = result
            .as_ref()
            .err()
            .filter(|_| record["status"] == "started")
        {
            record["source_kind"] = json!("operation-end");
            record["status"] = json!("refused");
            record["cleanup_result"] = json!("refused");
            record["reason"] = json!(archive_redact(&error.to_string()));
            archive_replace(&path, &archive_json(&record)?)?;
        }
        result
    })();
    CleanupOutcome {
        operation_id,
        result,
    }
}

pub(crate) fn end(
    common_dir: &Path,
    operation_id: &str,
    status: &str,
    plan: Option<&Path>,
    reason: Option<&str>,
) -> Result<(), CaptureError> {
    if !matches!(status, "completed" | "stopped")
        || (status == "completed" && reason.is_some())
        || (status == "stopped" && !reason.is_some_and(pipeline::stop_reason::is_stop_reason))
    {
        return Err(CaptureError("invalid status or reason".into()));
    }
    let entry = entry_id(operation_id)?;
    let store = EvidenceStore::open(common_dir)?;
    let _lock = lock(common_dir)?;
    let begin = store.read(&entry, operation_id)?;
    let (plan_path, plan_digest) = match plan {
        Some(path) => (
            Some(path.to_string_lossy().into_owned()),
            Some(digest_bytes(&fs::read(path)?)),
        ),
        None => (None, None),
    };
    let content =
        json!({"status":status,"reason":reason,"plan":plan_path,"plan_sha256":plan_digest});
    let id = format!("{operation_id}-end");
    match store.read(&entry, &id) {
        Ok(existing) if existing.content == content => return Ok(()),
        Ok(_) => {
            return Err(CaptureError(
                "operation already ended with different content".into(),
            ));
        }
        Err(StoreError::NotFound(_)) => {}
        Err(e) => return Err(e.into()),
    }
    store.publish(&event(
        &entry,
        operation_id,
        &id,
        &begin.phase,
        "operation-end",
        content,
    ))?;
    Ok(())
}

/// Runs one gate for a target closed by a main archive and for an open one, with a receipt path
/// that names neither, and reports for which target the gate result was captured.
#[cfg(test)]
pub(crate) fn probe_gate_scope(closed: &str, mut run: impl FnMut(&str, &str)) -> [bool; 2] {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(temp.path())
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let closures = archive_root(&root.join(".git")).join("closures");
    fs::create_dir_all(&closures).unwrap();
    fs::write(
        closures.join("closed.json"),
        json!({"source_worktree":root,"scope":closed,"boundary":"pipeline-clean"}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    for scope in ["closed", "open"] {
        for name in [format!("{scope}.md"), format!("{scope}.prompt.md")] {
            fs::write(root.join(".dev/plans").join(name), "# Plan\n").unwrap();
        }
    }
    // A gate that judges changes needs a committed baseline.
    for args in [
        &["add", "."][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root).unwrap();
    for scope in ["closed", "open"] {
        run(
            scope,
            &format!(".dev/pipeline/elsewhere/{scope}.receipt.md"),
        );
    }
    std::env::set_current_dir(original).unwrap();
    let store = EvidenceStore::open(&root.join(".git")).unwrap();
    let mut captured = [false, false];
    for directory in fs::read_dir(root.join(".git/gal/evidence/v1"))
        .into_iter()
        .flatten()
    {
        let entry = directory.unwrap().file_name().into_string().unwrap();
        if !entry.starts_with("entry-") {
            continue;
        }
        for record in entries(&store, &entry).unwrap() {
            if record.source_kind != "gate-result" {
                continue;
            }
            let receipt = record.content["receipt_path"].as_str().unwrap();
            for (index, scope) in ["closed", "open"].into_iter().enumerate() {
                captured[index] |= receipt.ends_with(&format!("{scope}.receipt.md"));
            }
        }
    }
    captured
}
