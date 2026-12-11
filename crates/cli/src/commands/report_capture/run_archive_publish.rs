use super::*;

/// The replacements that turn each quoted recorded snapshot body into a digest reference, in the
/// order of the records and of the snapshots inside each record.
pub(super) struct SnapshotReferences {
    /// One (quoted body, quoted reference) pair per distinct body.
    distinct: Vec<(String, String)>,
    /// One entry per recorded snapshot, as an index into `distinct`.
    order: Vec<usize>,
}

impl SnapshotReferences {
    pub(super) fn new<'a>(contents: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut distinct = Vec::new();
        let mut order = Vec::new();
        let mut known: HashMap<&'a str, usize> = HashMap::new();
        for content in contents {
            let mut snapshots = Vec::new();
            snapshot_texts(content, &mut snapshots, "");
            for (_, body) in snapshots {
                let index = *known.entry(body).or_insert_with(|| {
                    let reference = format!("version_sha256 {}", digest_bytes(body.as_bytes()));
                    distinct.push((format!("{body:?}"), format!("{reference:?}")));
                    distinct.len() - 1
                });
                order.push(index);
            }
        }
        Self { distinct, order }
    }

    /// Applies every replacement in order, with the same result as calling `str::replace` once
    /// per recorded snapshot.
    ///
    /// A step is skipped only when the text is byte-identical to a state in which the same
    /// pattern was already found absent: no step has changed the text since that check, so the
    /// replacement would be a no-op. A repeated pattern is never skipped by inspecting the
    /// replacement alone, because a replacement can end in a quote that forms a new occurrence
    /// together with the text that follows it.
    pub(super) fn apply(&self, mut text: String) -> String {
        // Steps are numbered from 1. `last_change` is the last step that changed the text, and
        // `absent_at[index]` is the last step that found that pattern absent, or 0 if none.
        let mut last_change = 0;
        let mut absent_at = vec![0; self.distinct.len()];
        for (step, &index) in (1..).zip(&self.order) {
            if absent_at[index] > last_change {
                continue;
            }
            let (pattern, replacement) = &self.distinct[index];
            if text.contains(pattern.as_str()) {
                text = text.replace(pattern.as_str(), replacement);
                last_change = step;
            } else {
                absent_at[index] = step;
            }
        }
        text
    }
}

pub(super) fn run_archive_metrics(
    root: &Path,
    frozen: &FrozenInputs,
) -> Result<Vec<(&'static str, String)>, CaptureError> {
    use pipeline::report::metrics;
    let input =
        MetricInput::from_frozen(frozen).map_err(|error| archive_error(error.to_string()))?;
    let roster =
        match fs::read_to_string(root.join("plugins/gal-core/conventions/governance-report.md")) {
            Ok(text) => text,
            Err(_) => pipeline::report::evidence::embedded_roster().to_owned(),
        };
    fn shown<T: std::fmt::Debug, E: std::fmt::Display>(result: Result<T, E>) -> String {
        match result {
            Ok(value) => format!("{value:#?}\n"),
            Err(error) => format!("error: {error}\n"),
        }
    }
    let population = "actual";
    Ok(vec![
        (
            "state-consistency",
            format!("{:#?}\n", metrics::state_consistency(&input, population)),
        ),
        (
            "receipt-rejection",
            format!("{:#?}\n", metrics::receipt_rejection(&input, population)),
        ),
        ("security", shown(metrics::security(&input, population))),
        (
            "correctness",
            shown(metrics::correctness(&input, population)),
        ),
        (
            "cost-efficiency",
            shown(metrics::cost_efficiency(&input, population)),
        ),
        (
            "failure-recovery",
            shown(metrics::failure_recovery(&input, population)),
        ),
        (
            "correction-effectiveness",
            shown(correction_effectiveness(
                &input,
                population,
                CorrectionScope::Run,
            )),
        ),
        (
            "design-effectiveness",
            shown(pipeline::report::design::design_effectiveness(
                &input, population, &roster,
            )),
        ),
    ])
}

pub(super) fn run_archive_summary(
    manifest: &Value,
    timeline: &mut [(u64, String, &EvidenceRecord)],
    usage: &[pipeline::usage::reconcile::ObservationRecord],
    items: &BTreeMap<String, Value>,
) -> String {
    timeline.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let shown = |value: &Value| match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    let mut text = String::from("# Execution summary\n\n");
    for field in [
        "identity",
        "plan",
        "outcome",
        "end_unix_ms",
        "cutoff_unix_ms",
        "gal_version",
        "code",
        "boundary_note",
    ] {
        text.push_str(&format!("- {field}: {}\n", shown(&manifest[field])));
    }
    text.push_str("\n## Records in order\n\n");
    text.push_str("Records with the same time have no confirmed order.\n\n");
    text.push_str("| Time (ms) | Phase | Task | Attempt | Kind | Record |\n");
    text.push_str("| --- | --- | --- | --- | --- | --- |\n");
    let mut attempts: Vec<&str> = Vec::new();
    for (time, name, record) in timeline.iter() {
        let attempt = record.attempt_id.as_deref();
        if let Some(attempt) = attempt.filter(|attempt| !attempts.contains(attempt)) {
            attempts.push(attempt);
        }
        text.push_str(&format!(
            "| {time} | {} | {} | {} | {} | [{}]({name}) |\n",
            record.phase,
            record.task_id.as_deref().unwrap_or("-"),
            attempt.unwrap_or("-"),
            record.source_kind,
            record.event_id,
        ));
    }
    text.push_str("\n## Usage by attempt\n\n| Attempt | Usage |\n| --- | --- |\n");
    for attempt in attempts {
        let count = usage
            .iter()
            .filter(|record| record.observation.identity.attempt_id.as_deref() == Some(attempt))
            .count();
        let value = match count {
            0 => "not provided".to_owned(),
            count => format!("{count} observation(s)"),
        };
        text.push_str(&format!("| {attempt} | {value} |\n"));
    }
    text.push_str("\n## Plan and prompt versions\n\n");
    for version in manifest["versions"].as_array().into_iter().flatten() {
        match version["stored"].as_str() {
            Some(name) => text.push_str(&format!(
                "- {}: [{name}]({name})\n",
                shown(&version["path"])
            )),
            None => text.push_str(&format!(
                "- {}: commit {} blob {}\n",
                shown(&version["path"]),
                shown(&version["commit"]),
                shown(&version["blob"])
            )),
        }
    }
    text.push_str("\n## Evidence files\n\n");
    for name in items.keys().filter(|name| !name.starts_with("records/")) {
        text.push_str(&format!("- [{name}]({name})\n"));
    }
    text.push_str("\n## Known gaps\n\n");
    let gaps: Vec<_> = manifest["gaps"].as_array().into_iter().flatten().collect();
    if gaps.is_empty() {
        text.push_str("None recorded.\n");
    }
    for gap in gaps {
        text.push_str(&format!("- {}\n", shown(gap)));
    }
    text
}

/// The package bytes of each item of a saved selection. A changed or missing source refuses.
pub(super) fn run_archive_bodies(
    common: &Path,
    root: &Path,
    manifest: &Value,
) -> Result<BTreeMap<String, Vec<u8>>, CaptureError> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    run_archive_bodies_workers(cores, common, root, manifest)
}

/// One origin to check, in manifest order. `origin` is absent for an item without origins, which
/// refuses at its place in the order. `last` marks the origin whose sealed content is the body.
struct BodyWork<'a> {
    name: &'a String,
    item: &'a Value,
    origin: Option<&'a Value>,
    last: bool,
}

/// `run_archive_bodies` on at most `cores` workers. Each origin is read, sealed and compared on
/// its own. Only the last origin of an item returns its content, so memory stays at the bodies
/// themselves. The results are consumed in manifest order, so the first error is the sequential one.
pub(super) fn run_archive_bodies_workers(
    cores: usize,
    common: &Path,
    root: &Path,
    manifest: &Value,
) -> Result<BTreeMap<String, Vec<u8>>, CaptureError> {
    let items = manifest["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let mut work = Vec::new();
    for (name, item) in items {
        let origins = item["origins"]
            .as_array()
            .filter(|origins| !origins.is_empty());
        match origins {
            None => work.push(BodyWork {
                name,
                item,
                origin: None,
                last: true,
            }),
            Some(origins) => {
                for (index, origin) in origins.iter().enumerate() {
                    work.push(BodyWork {
                        name,
                        item,
                        origin: Some(origin),
                        last: index + 1 == origins.len(),
                    });
                }
            }
        }
    }
    let results = parallel_map_workers(cores, &work, |unit| {
        let origin = unit
            .origin
            .ok_or_else(|| archive_error("archive item lacks an origin"))?;
        let raw = recipe_bytes(common, root, &origin["recipe"])?;
        let label = origin["source"].as_str().unwrap_or(unit.name);
        let sealed = archived_source(SourceClass::Live, Path::new(label), &raw)?;
        if sealed.original_sha256.as_deref() != origin["original_sha256"].as_str()
            || sealed.archived_sha256.as_deref() != unit.item["sha256"].as_str()
        {
            return Err(archive_error(format!(
                "archive source changed after selection: {label}"
            )));
        }
        Ok(unit
            .last
            .then(|| sealed.content.unwrap_or_default().into_bytes()))
    });
    let mut bodies = BTreeMap::new();
    for (unit, result) in work.iter().zip(results) {
        if let Some(body) = result? {
            bodies.insert(unit.name.clone(), body);
        }
    }
    Ok(bodies)
}

/// The manifest inside the ZIP. It keeps identities and digests and leaves out the local paths
/// and recipes that only a retry needs.
pub(super) fn published_manifest(selection: &Value) -> Value {
    let mut manifest = selection.clone();
    if let Some(fields) = manifest.as_object_mut() {
        fields.remove("source_worktree");
    }
    // The local paths of left-out files stay in the saved selection only.
    for entry in manifest
        .get_mut("left_out_executables")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(fields) = entry.as_object_mut() {
            fields.remove("path");
        }
    }
    for item in manifest["items"]
        .as_object_mut()
        .into_iter()
        .flat_map(|items| items.values_mut())
    {
        for origin in item["origins"].as_array_mut().into_iter().flatten() {
            if let Some(fields) = origin.as_object_mut() {
                fields.remove("recipe");
            }
        }
    }
    manifest
}

pub(super) fn run_archive_zip(
    manifest: &Value,
    bodies: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<u8>, CaptureError> {
    use std::io::Write;
    let failed = |error: &dyn std::fmt::Display| archive_error(format!("ZIP write: {error}"));
    // Fixed order, time and method make a retry produce the same bytes.
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o644);
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let manifest = serde_json::to_vec_pretty(&published_manifest(manifest))
        .map_err(|error| archive_error(error.to_string()))?;
    for (name, body) in std::iter::once((RUN_ARCHIVE_MANIFEST, &manifest))
        .chain(bodies.iter().map(|(name, body)| (name.as_str(), body)))
    {
        writer
            .start_file(name, options)
            .map_err(|error| failed(&error))?;
        writer.write_all(body).map_err(|error| failed(&error))?;
    }
    Ok(writer
        .finish()
        .map_err(|error| failed(&error))?
        .into_inner())
}

/// Reads every entry of an archive back and compares it with the saved selection.
pub(super) fn check_run_archive_bytes(bytes: &[u8], manifest: &Value) -> Result<(), CaptureError> {
    use std::io::Read;
    let failed = |error: &dyn std::fmt::Display| archive_error(format!("ZIP read: {error}"));
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| failed(&error))?;
    let items = manifest["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let mut contents = BTreeMap::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|error| failed(&error))?;
        let name = file.name().map_err(|error| failed(&error))?.into_owned();
        let mut body = Vec::new();
        file.read_to_end(&mut body)
            .map_err(|error| failed(&error))?;
        if contents.insert(name, body).is_some() {
            return Err(archive_error("archive holds a duplicate entry"));
        }
    }
    let stored: Value = contents
        .remove(RUN_ARCHIVE_MANIFEST)
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| archive_error("archive manifest is unreadable"))?;
    if stored != published_manifest(manifest) {
        return Err(archive_error(
            "archive manifest differs from the saved selection",
        ));
    }
    if !contents.keys().eq(items.keys()) {
        return Err(archive_error("archive entries differ from its manifest"));
    }
    for (name, body) in &contents {
        if items[name]["sha256"].as_str() != Some(digest_bytes(body).as_str()) {
            return Err(archive_error(format!("archive entry changed: {name}")));
        }
    }
    let summary = contents
        .get(RUN_ARCHIVE_SUMMARY)
        .map(|body| String::from_utf8_lossy(body))
        .ok_or_else(|| archive_error("archive lacks its summary"))?;
    for link in summary.split("](").skip(1) {
        let target = link.split(')').next().unwrap_or_default();
        if !contents.contains_key(target) {
            return Err(archive_error(format!(
                "summary reference is outside the archive: {target}"
            )));
        }
    }
    Ok(())
}

pub(super) fn run_archive_file_name(manifest: &Value) -> Result<String, CaptureError> {
    let field = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.is_empty() && run_archive_name_part(text) == *text)
            .map(str::to_owned)
            .ok_or_else(|| archive_error("unsafe archive name field"))
    };
    let end = manifest["end_unix_ms"]
        .as_u64()
        .ok_or_else(|| archive_error("missing archive end time"))?;
    let time = ::test_engine::run::utc_rfc3339(UNIX_EPOCH + std::time::Duration::from_millis(end))
        .replace(['-', ':', '.'], "");
    Ok(format!(
        "{time}__{}__{}.zip",
        field(&manifest["plan"])?,
        field(&manifest["identity"]["id"])?
    ))
}

/// Writes a temporary file, reads it back and publishes it without replacing any file.
pub(super) fn publish_run_archive(
    primary: &Path,
    manifest: &Value,
    bytes: &[u8],
) -> Result<PathBuf, CaptureError> {
    let directory = primary.join(".dev/reports/evidences");
    let target = directory.join(run_archive_file_name(manifest)?);
    check_archive_path(&target)?;
    let existing = |target: &Path| -> Result<(), CaptureError> {
        if fs::read(target)? != bytes {
            return Err(archive_error(format!(
                "a different archive already has the name {}",
                target.display()
            )));
        }
        check_run_archive_bytes(bytes, manifest)
    };
    if target.try_exists()? {
        existing(&target)?;
        return Ok(target);
    }
    let temporary = target.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let published = (|| -> Result<(), CaptureError> {
        archive_write(&temporary, bytes)?;
        #[cfg(test)]
        tests::run_archive_write_hook(&temporary);
        let written = fs::read(&temporary)?;
        if written != bytes {
            return Err(archive_error("archive read-back differs"));
        }
        check_run_archive_bytes(&written, manifest)?;
        match fs::hard_link(&temporary, &target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => existing(&target),
            Err(error) => Err(error.into()),
        }
    })();
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound && published.is_ok() => {
            return Err(error.into());
        }
        _ => {}
    }
    published.map(|()| target)
}

pub(super) fn run_archive_context(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<(PathBuf, PathBuf, String, Value), CaptureError> {
    check_archive_path(worktree)?;
    let root = worktree.canonicalize()?;
    let common = pipeline::support::git_dir::git_common_dir_in(&root)
        .map_err(CaptureError)?
        .canonicalize()?;
    let scope = identity.evidence_scope()?;
    let terminal = retired_record(&EvidenceStore::open(&common)?, &scope)?
        .ok_or_else(|| archive_error("this execution has no terminal record"))?
        .content;
    if terminal["source_worktree"] != json!(root) {
        return Err(archive_error("terminal record names another worktree"));
    }
    Ok((root, common, scope, terminal))
}

pub(super) fn saved_selection(common: &Path, scope: &str) -> Result<Option<Value>, CaptureError> {
    match EvidenceStore::open(common)?.read(scope, SELECTION_EVENT) {
        Ok(record) => Ok(Some(record.content)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
