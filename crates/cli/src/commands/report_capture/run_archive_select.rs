use super::*;

/// The records of one archive, keyed by scope and event id, with how each one joined the archive.
type ArchiveRecords = BTreeMap<(String, String), (EvidenceRecord, &'static str)>;

/// What the select steps read and never change.
struct SelectInput<'a> {
    common: &'a Path,
    root: &'a Path,
    identity: &'a ArchiveIdentity,
    terminal: &'a Value,
    store: EvidenceStore,
    kind: &'static str,
    id: &'a str,
    evidence_scope: String,
    scope: &'a str,
    receipt: PathBuf,
    end: u64,
    cutoff: u64,
}

impl<'a> SelectInput<'a> {
    /// Open the evidence store and read the identity, the plan scope and the cutoff of the ended
    /// execution from its terminal record.
    fn open(
        common: &'a Path,
        root: &'a Path,
        identity: &'a ArchiveIdentity,
        terminal: &'a Value,
    ) -> Result<Self, CaptureError> {
        let store = EvidenceStore::open(common)?;
        let (kind, id) = identity.kind_and_id();
        let evidence_scope = identity.evidence_scope()?;
        let number = |field: &str| {
            terminal[field]
                .as_u64()
                .ok_or_else(|| archive_error(format!("terminal record lacks {field}")))
        };
        let (end, cutoff) = (number("end_unix_ms")?, number("cutoff_unix_ms")?);
        let scope = terminal["plan_scope"]
            .as_str()
            .ok_or_else(|| archive_error("terminal record lacks plan_scope"))?;
        correction_store_id(&json!(scope))?;
        let receipt = root
            .join(".dev/pipeline")
            .join(scope)
            .join("preflight.receipt.md");
        Ok(Self {
            common,
            root,
            identity,
            terminal,
            store,
            kind,
            id,
            evidence_scope,
            scope,
            receipt,
            end,
            cutoff,
        })
    }
}

/// What the select steps collect while they run.
struct SelectWork<'a, 'r> {
    items: ArchiveItems<'a>,
    gaps: BTreeSet<String>,
    versions: Vec<PlanVersion>,
    registered: BTreeSet<PathBuf>,
    embedded: HistoricalSources,
    removed: RemovedSources<'a>,
    timeline: Vec<(u64, String, &'r EvidenceRecord)>,
    /// Executable copies of the scope that the archive leaves out, for the boundary archive.
    left_out: Vec<LeftOutExecutable>,
}

impl<'a> SelectWork<'a, '_> {
    fn new(input: &SelectInput<'a>) -> Self {
        Self {
            items: ArchiveItems::new(input.common, input.root),
            gaps: BTreeSet::new(),
            versions: Vec::new(),
            registered: BTreeSet::new(),
            embedded: HistoricalSources::new(),
            removed: RemovedSources {
                prior: None,
                referenced: BTreeMap::new(),
                origin: None,
            },
            timeline: Vec::new(),
            left_out: Vec::new(),
        }
    }
}

/// Collects the fixed source set of one ended execution and the first metric results.
pub(super) fn select_run_archive(
    common: &Path,
    root: &Path,
    identity: &ArchiveIdentity,
    terminal: &Value,
) -> Result<Value, CaptureError> {
    let mut clock = ArchivePhaseClock::start("select");
    let input = SelectInput::open(common, root, identity, terminal)?;
    let mut records = collect_run_records(&input, &mut clock)?;
    let frozen = freeze_run_inputs(&input, &mut clock)?;
    add_context_records(&input, &frozen, &mut records, &mut clock)?;
    let mut work = SelectWork::new(&input);
    insert_record_items(&input, &mut work, &records, &mut clock)?;
    insert_usage_items(&input, &frozen, &mut work, &mut clock)?;
    walk_pending_sources(&input, &mut work, &mut clock)?;
    record_gap_markers(&input, &mut work, &mut clock)?;
    let refs = durable_refs(input.root, input.scope)?;
    clock.lap("durable_refs", refs.len());
    let code = resolve_code_version(&input, &refs, &mut work, &mut clock)?;
    collect_plan_versions(&input, &refs, &records, &mut work)?;
    let referenced = resolve_plan_versions(&input, &refs, &mut work, &mut clock)?;
    let metrics = add_metric_items(&input, &frozen, &mut work, &mut clock)?;
    build_manifest(
        &input,
        frozen.as_ref(),
        (code, referenced, metrics),
        &mut work,
        &mut clock,
    )
}

/// Evidence of this execution only: its own scope, its operations and its entry chain.
fn collect_run_records(
    input: &SelectInput,
    clock: &mut ArchivePhaseClock,
) -> Result<ArchiveRecords, CaptureError> {
    let &SelectInput {
        common,
        kind,
        id,
        cutoff,
        ..
    } = input;
    let store = &input.store;
    let receipt = &input.receipt;
    let evidence_scope = &input.evidence_scope;
    // Evidence of this execution only: its own scope, its operations and its entry chain.
    let in_time = |record: &EvidenceRecord| {
        record.recorded_at_unix_ms <= cutoff && record.source_kind != SELECTION_EVENT
    };
    let mut records: BTreeMap<(String, String), (EvidenceRecord, &str)> = BTreeMap::new();
    let own: Vec<_> = entries(store, evidence_scope)?
        .into_iter()
        .filter(in_time)
        .collect();
    let mut operations: BTreeSet<String> = own
        .iter()
        .map(|record| record.operation_id.clone())
        .collect();
    for record in own
        .iter()
        .filter(|record| record.source_kind == "entry-chain")
    {
        let members = record.content["members"]
            .as_array()
            .ok_or_else(|| archive_error("malformed entry chain"))?;
        operations.extend(members.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    for record in own {
        records.insert(
            (evidence_scope.clone(), record.event_id.clone()),
            (record, "run"),
        );
    }
    let mut entry_scopes: BTreeSet<String> = operations
        .iter()
        .filter_map(|operation| entry_id(operation).ok())
        .collect();
    if kind == "run" {
        for directory in fs::read_dir(common.join("gal/evidence/v1"))? {
            let directory = directory?;
            let name = directory.file_name().to_string_lossy().into_owned();
            if name.starts_with("entry-")
                && !name.starts_with("entry-scope-")
                && directory.file_type()?.is_dir()
                && entries(store, &name)?.iter().any(|record| {
                    record.source_kind == "operation-begin"
                        && record.content["run_id"].as_str() == Some(id)
                })
            {
                entry_scopes.insert(name);
            }
        }
        if let Some(association) = lookup_run_generation(common, receipt, id)? {
            records.insert(
                (association.run_id.clone(), association.event_id.clone()),
                (association, "run"),
            );
        }
    }
    for entry in &entry_scopes {
        for record in entries(store, entry)?.into_iter().filter(in_time) {
            records.insert((entry.clone(), record.event_id.clone()), (record, "run"));
        }
    }
    clock.lap("records_collect", records.len());
    Ok(records)
}

/// Freeze the inputs of the run at the cutoff. An entry has none.
fn freeze_run_inputs(
    input: &SelectInput,
    clock: &mut ArchivePhaseClock,
) -> Result<Option<pipeline::report::FrozenInputs>, CaptureError> {
    let &SelectInput {
        common,
        identity,
        cutoff,
        ..
    } = input;
    let frozen = match identity {
        ArchiveIdentity::Run(run) => Some(
            pipeline::report::freeze_inputs_at(common, run, cutoff)
                .map_err(|error| archive_error(error.to_string()))?,
        ),
        ArchiveIdentity::Entry(_) => None,
    };
    clock.lap(
        "freeze_inputs",
        frozen.as_ref().map_or(0, |frozen| frozen.records.len()),
    );
    Ok(frozen)
}

/// Add the context records that the frozen inputs name and the archive does not hold yet.
fn add_context_records(
    input: &SelectInput,
    frozen: &Option<pipeline::report::FrozenInputs>,
    records: &mut ArchiveRecords,
    clock: &mut ArchivePhaseClock,
) -> Result<(), CaptureError> {
    let store = &input.store;
    for source in frozen.iter().flat_map(|frozen| &frozen.scoped_evidence) {
        let key = (source.scope.clone(), source.event_id.clone());
        if source.membership == EvidenceMembership::Context && !records.contains_key(&key) {
            let record = store.read(&source.scope, &source.event_id)?;
            records.insert(key, (record, "context"));
        }
    }
    clock.lap("context_records", records.len());
    Ok(())
}

/// Records, with the plan and prompt versions they name.
fn insert_record_items<'r>(
    input: &SelectInput,
    work: &mut SelectWork<'_, 'r>,
    records: &'r ArchiveRecords,
    clock: &mut ArchivePhaseClock,
) -> Result<(), CaptureError> {
    let &SelectInput {
        common,
        root,
        scope,
        ..
    } = input;
    let SelectWork {
        items,
        gaps,
        versions,
        registered,
        embedded,
        removed,
        timeline,
        ..
    } = work;
    // Each record item is read and sealed on its own, so all of them are prepared in parallel and
    // then inserted in record order below.
    let record_items: Vec<(String, String, Value)> = records
        .iter()
        .map(|((record_scope, event_id), (_, membership))| {
            let folder = if *membership == "context" {
                "context"
            } else {
                "records"
            };
            let name = format!(
                "{folder}/{}/{}.json",
                run_archive_name_part(record_scope),
                run_archive_name_part(event_id)
            );
            (
                name,
                format!("evidence:{record_scope}/{event_id}"),
                json!({"record":[record_scope, event_id]}),
            )
        })
        .collect();
    let prepared_records = parallel_map(&record_items, |(_, label, recipe)| {
        prepare_archive_item(common, root, label, recipe)
    });
    clock.lap("records_prepare", record_items.len());
    let mut records_registered = Duration::ZERO;
    for ((((record_scope, event_id), (record, membership)), (name, label, recipe)), prepared) in
        records.iter().zip(record_items).zip(prepared_records)
    {
        items.insert_prepared(Some(name.clone()), &label, membership, recipe, prepared?)?;
        if *membership == "context" {
            continue;
        }
        timeline.push((record.recorded_at_unix_ms, name, record));
        let value =
            serde_json::to_value(record).map_err(|error| archive_error(error.to_string()))?;
        let mut snapshots = Vec::new();
        snapshot_texts(&value, &mut snapshots, "");
        let mut content = record.content.clone();
        if matches!(record.source_kind.as_str(), "run" | "criterion-manifest") {
            for field in ["source", "prompt"] {
                let (Some(path), Some(sha256)) = (
                    record.content[format!("{field}_path")]
                        .as_str()
                        .filter(|path| !path.is_empty()),
                    record.content[format!("{field}_sha256")].as_str(),
                ) else {
                    continue;
                };
                versions.push(PlanVersion {
                    path: root.join(path),
                    sha256: sha256.to_owned(),
                    recipe: None,
                });
                if let Some(fields) = content.as_object_mut() {
                    fields.remove(&format!("{field}_path"));
                }
            }
        }
        for (pointer, text) in snapshots {
            let sha256 = digest_bytes(text.as_bytes());
            let field = if pointer.ends_with("/source_snapshot") {
                "source"
            } else {
                "prompt"
            };
            let path = record.content[format!("{field}_path")]
                .as_str()
                .or_else(|| {
                    record.content["documentation_binding"][format!("{field}_path")].as_str()
                });
            let fallback = match field {
                "source" => format!(".dev/plans/{scope}.md"),
                _ => format!(".dev/plans/{scope}.prompt.md"),
            };
            versions.push(PlanVersion {
                path: root.join(path.unwrap_or(&fallback)),
                sha256,
                recipe: Some(json!({"snapshot":[record_scope, event_id, pointer]})),
            });
        }
        drop_unwritten_receipts(root, record, &mut content, gaps);
        let since = archive_timing_stamp();
        registered_archive_paths(&content, root, registered, embedded, removed, None)?;
        archive_timing_add(&mut records_registered, since);
    }
    if archive_timing_enabled() {
        eprintln!(
            "archive-timing scope=select records_registered_ms={} registered={} {}",
            records_registered.as_millis(),
            registered.len(),
            items.timing_fields()
        );
    }
    clock.lap("records_insert", records.len());
    Ok(())
}

/// Usage records inside the cutoff.
fn insert_usage_items(
    input: &SelectInput,
    frozen: &Option<pipeline::report::FrozenInputs>,
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<(), CaptureError> {
    let &SelectInput {
        common, root, id, ..
    } = input;
    let items = &mut work.items;
    // Usage records inside the cutoff.
    if let Some(frozen) = &frozen {
        let mut usage = BTreeSet::new();
        archive_files(
            &common.join("gal/usage/v1").join(id),
            &mut usage,
            true,
            None,
        )?;
        let mut usage_items: Vec<(String, String, Value)> = Vec::new();
        for path in usage {
            let (Some(record), Some(folder)) = (
                path.file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".record.json")),
                path.parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            if frozen.usage_evidence_ids.contains_key(record)
                || frozen.snapshot_ids.contains_key(record)
            {
                usage_items.push((
                    format!(
                        "usage/{}/{}.json",
                        run_archive_name_part(folder),
                        run_archive_name_part(record)
                    ),
                    format!("usage:{id}/{record}"),
                    json!({"file":path}),
                ));
            }
        }
        let prepared_usage = parallel_map(&usage_items, |(_, label, recipe)| {
            prepare_archive_item(common, root, label, recipe)
        });
        for ((name, label, recipe), prepared) in usage_items.into_iter().zip(prepared_usage) {
            items.insert_prepared(Some(name), &label, "run", recipe, prepared?)?;
        }
    }
    clock.lap("usage", items.items.len());
    Ok(())
}

/// Runtime files of the scope, then outputs that the records of this execution registered.
fn walk_pending_sources(
    input: &SelectInput,
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<(), CaptureError> {
    let &SelectInput {
        common,
        root,
        kind,
        id,
        scope,
        ..
    } = input;
    let store = &input.store;
    let receipt = &input.receipt;
    let SelectWork {
        items,
        gaps,
        versions,
        registered,
        embedded,
        removed,
        left_out,
        ..
    } = work;
    // Runtime files of the scope, then outputs that the records of this execution registered.
    let generations = run_generations(store, receipt)?;
    // The receipt of the last handback names no run. The latest generation owns it.
    let handback = generations
        .last()
        .filter(|record| record.content["run_id"].as_str() == Some(id))
        .map(|_| receipt.with_file_name("pipeline-handback-check.receipt.md"));
    let others: Vec<String> = generations
        .iter()
        .filter_map(|record| record.content["run_id"].as_str())
        .filter(|run| *run != id)
        .map(str::to_owned)
        .collect();
    let own_run = (kind == "run").then_some(id);
    let context = PendingContext {
        own_run,
        others: &others,
        scope,
    };
    clock.lap("generations", generations.len());
    let mut files = BTreeSet::new();
    if own_run.is_some() {
        run_scope_files(root, &root.join(".dev/pipeline").join(scope), &mut files)?;
    }
    clock.lap("run_scope_files", files.len());
    for left in left_out_test_run_binaries(root, &mut files, registered) {
        gaps.insert(format!("test-run executable copy left out: {}", left.label));
        left_out.push(left);
    }
    screen_scope_binaries(&files)?;
    clock.lap("binary_screen", files.len());
    files.extend(registered.iter().cloned());
    let plans = root.join(".dev/plans");
    let mut pending: Vec<PathBuf> = files.into_iter().collect();
    let mut inspected = BTreeSet::new();
    // Snapshots and specs that a proven host close may have removed.
    let mut host_removed = BTreeSet::new();
    // Sources read and sealed ahead of the walk. The walk itself stays sequential, because each
    // file can add new pending paths and change the attribution of later files.
    let mut prefetched: HashMap<PathBuf, PendingSource> = HashMap::new();
    let batch_size = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .saturating_mul(PENDING_BATCH_PER_WORKER);
    clock.lap("pending_collect", pending.len());
    let walk_started = archive_timing_stamp();
    let mut walk = PendingWalkTiming::default();
    let walk_report = |walk: &PendingWalkTiming, items: &ArchiveItems<'_>, pending: usize| {
        if let Some(started) = walk_started {
            eprintln!(
                "archive-timing scope=pending_walk progress {} pending={pending} {}",
                walk.fields(started.elapsed()),
                items.timing_fields()
            );
        }
    };
    while let Some(path) = pending.pop() {
        if walk_started.is_some() {
            walk.popped += 1;
            if walk.popped % 10_000 == 0 {
                walk_report(&walk, items, pending.len());
            }
        }
        let since = archive_timing_stamp();
        let ahead = prefetched.remove(&path);
        if !inspected.insert(path.clone())
            || path.starts_with(&plans)
            || path.starts_with(common)
            || excluded_run_source(root, &path)
        {
            archive_timing_add(&mut walk.skip, since);
            continue;
        }
        archive_timing_add(&mut walk.skip, since);
        let since = archive_timing_stamp();
        // A recorded receipt text stays in its record when its file is gone.
        // `String::new()` is the smallest digest, so the first key at or after it holds `path`
        // exactly when any key does.
        if !path.exists()
            && embedded
                .range((path.clone(), String::new())..)
                .next()
                .is_some_and(|((known, _), _)| *known == path)
        {
            archive_timing_add(&mut walk.exists, since);
            continue;
        }
        if !path.exists() && host_removed.contains(&path) {
            gaps.insert(format!(
                "removed by the host close: {}",
                run_archive_label(root, &path)
            ));
            archive_timing_add(&mut walk.exists, since);
            continue;
        }
        archive_timing_add(&mut walk.exists, since);
        let source = match ahead {
            Some(source) => source,
            None => {
                let since = archive_timing_stamp();
                // Read this path and the next pending paths that the walk will pop, in pop order.
                // Sources still held from earlier batches count against the bound, so parsed
                // values never exceed one batch.
                let limit = batch_size.saturating_sub(prefetched.len()).max(1);
                let mut batch = vec![path.clone()];
                let mut chosen = BTreeSet::from([path.clone()]);
                for candidate in pending.iter().rev() {
                    if batch.len() >= limit {
                        break;
                    }
                    if inspected.contains(candidate)
                        || prefetched.contains_key(candidate)
                        || candidate.starts_with(&plans)
                        || candidate.starts_with(common)
                        || !chosen.insert(candidate.clone())
                    {
                        continue;
                    }
                    batch.push(candidate.clone());
                }
                archive_timing_add(&mut walk.batch_select, since);
                let since = archive_timing_stamp();
                if since.is_some() {
                    walk.batches += 1;
                    walk.batch_paths += batch.len();
                }
                prefetched.extend(read_pending_sources(common, root, &context, &batch));
                archive_timing_add(&mut walk.read_ahead, since);
                prefetched
                    .remove(&path)
                    .ok_or_else(|| archive_error("pending archive source was not read"))?
            }
        };
        let PendingRead {
            names_own,
            foreign,
            prompt_backup_sha256,
            prepared,
            parsed,
            cleaned,
        } = source.read?;
        let label = run_archive_label(root, &path);
        let unattributed = !names_own
            && !others.is_empty()
            && !registered.contains(&path)
            && handback.as_ref() != Some(&path);
        if foreign || unattributed {
            if !foreign {
                gaps.insert(format!("unattributed shared file left in place: {label}"));
            }
            continue;
        }
        if let Some(sha256) = prompt_backup_sha256 {
            versions.push(PlanVersion {
                path: root.join(format!(".dev/plans/{scope}.prompt.md")),
                sha256,
                recipe: Some(json!({"file":path})),
            });
            continue;
        }
        let since = archive_timing_stamp();
        items.insert_prepared(None, &label, "run", json!({"file":path}), prepared?)?;
        archive_timing_add(&mut walk.insert, since);
        if since.is_some() {
            walk.files += 1;
        }
        if let Some(mut value) = parsed {
            let since = archive_timing_stamp();
            let mut named = BTreeSet::new();
            if let Some(cleaned) = cleaned {
                if let Some(cleaned) = cleaned? {
                    let state = std::mem::take(&mut value["state"]);
                    registered_archive_paths(
                        &state,
                        root,
                        &mut named,
                        embedded,
                        removed,
                        Some(&cleaned),
                    )?;
                    host_removed.extend([cleaned.snapshot, cleaned.spec]);
                }
            }
            registered_archive_paths(&value, root, &mut named, embedded, removed, None)?;
            registered.extend(named.iter().cloned());
            pending.extend(named);
            archive_timing_add(&mut walk.registered, since);
        }
    }
    if let Some(started) = walk_started {
        eprintln!(
            "archive-timing scope=pending_walk done {} registered={} {}",
            walk.fields(started.elapsed()),
            registered.len(),
            items.timing_fields()
        );
    }
    clock.lap("pending_walk", walk.popped);
    Ok(())
}

/// Note the usage gap markers that no record owns.
fn record_gap_markers(
    input: &SelectInput,
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<(), CaptureError> {
    let root = input.root;
    let gaps = &mut work.gaps;
    for (path, bytes, _) in gap_markers(root)? {
        gaps.insert(format!(
            "unowned usage-gap marker left in place: {} sha256 {}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            digest_bytes(&bytes)
        ));
    }
    clock.lap("gap_markers", gaps.len());
    Ok(())
}

/// The code version: a reference when durable history keeps the final commit, otherwise a diff.
fn resolve_code_version(
    input: &SelectInput,
    refs: &[String],
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<Value, CaptureError> {
    let &SelectInput {
        root,
        kind,
        id,
        terminal,
        ..
    } = input;
    let store = &input.store;
    let items = &mut work.items;
    let code = if kind == "run" {
        let base = store
            .read(id, "run")
            .ok()
            .and_then(|record| record.content["git_base"].as_str().map(str::to_owned))
            .filter(|base| base != "unknown");
        let last = match terminal["handoff"]["head"].as_str() {
            Some(head) => head.to_owned(),
            None => run_archive_git_line(root, &["rev-parse", "HEAD"])?,
        };
        let kept = refs
            .iter()
            .find(|name| cleanup_git(root, &["merge-base", "--is-ancestor", &last, name]).is_some())
            .cloned();
        if kept.is_none() {
            let base = base.as_deref().ok_or_else(|| {
                archive_error("unreachable final commit has no recorded base commit")
            })?;
            items.add_archive_item(
                Some("git/changes.diff".into()),
                "git:diff",
                "run",
                json!({"diff":[base, last]}),
            )?;
        }
        json!({"base_commit":base,"final_commit":last,"final_reachable_from":kept})
    } else {
        json!({"not_applicable":"no run is bound to this entry"})
    };
    clock.lap("git_code", refs.len());
    Ok(code)
}

/// Collect the plan and prompt versions that the current files and the entry records name.
fn collect_plan_versions(
    input: &SelectInput,
    refs: &[String],
    records: &ArchiveRecords,
    work: &mut SelectWork,
) -> Result<(), CaptureError> {
    let &SelectInput {
        root, kind, scope, ..
    } = input;
    let plans = root.join(".dev/plans");
    let SelectWork { versions, gaps, .. } = work;
    for suffix in [".md", ".prompt.md"] {
        let path = plans.join(format!("{scope}{suffix}"));
        if path.is_file() {
            versions.push(PlanVersion {
                sha256: digest_bytes(&fs::read(&path)?),
                recipe: Some(json!({"file":path})),
                path,
            });
        }
    }
    if kind == "entry" {
        for (record, _) in records.values() {
            let Some(sha256) = record.content["prompt_sha256"].as_str() else {
                continue;
            };
            if record.source_kind == "preflight-entry"
                && !versions.iter().any(|version| version.sha256 == sha256)
            {
                let path = plans.join(format!("{scope}.prompt.md"));
                let relative = format!(".dev/plans/{scope}.prompt.md");
                if durable_version(root, refs, &relative, sha256)?.is_some() {
                    versions.push(PlanVersion {
                        path,
                        sha256: sha256.to_owned(),
                        recipe: None,
                    });
                } else {
                    gaps.insert(format!("prompt version not retained: sha256 {sha256}"));
                }
            }
        }
    }
    Ok(())
}

/// Resolve each version to a reference when durable history keeps it, otherwise to its bytes.
fn resolve_plan_versions(
    input: &SelectInput,
    refs: &[String],
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<Vec<Value>, CaptureError> {
    let &SelectInput { common, root, .. } = input;
    let versions = std::mem::take(&mut work.versions);
    let items = &mut work.items;
    let mut grouped: BTreeMap<(String, PathBuf), Vec<Value>> = BTreeMap::new();
    for version in versions {
        grouped
            .entry((version.sha256, version.path))
            .or_default()
            .extend(version.recipe);
    }
    clock.lap("versions_collect", grouped.len());
    let mut referenced = Vec::new();
    for ((sha256, path), recipes) in grouped {
        let relative = path
            .strip_prefix(root)
            .map_err(|_| archive_error("recorded plan path is outside the worktree"))?
            .to_string_lossy()
            .replace('\\', "/");
        if let Some((commit, blob)) = durable_version(root, refs, &relative, &sha256)? {
            referenced.push(json!({"path":relative,"sha256":sha256,"commit":commit,"blob":blob}));
            continue;
        }
        let matches = |recipe: &Value| {
            recipe_bytes(common, root, recipe).is_ok_and(|bytes| digest_bytes(&bytes) == sha256)
        };
        let recipe = recipes
            .into_iter()
            .chain([json!({"file":path})])
            .find(|recipe| matches(recipe))
            .or_else(|| {
                let commits = cleanup_git(root, &["log", "--format=%H", "HEAD", "--", &relative])?;
                String::from_utf8_lossy(&commits)
                    .lines()
                    .map(|commit| json!({"blob":format!("{commit}:{relative}")}))
                    .find(|recipe| matches(recipe))
            })
            .ok_or_else(|| {
                archive_error(format!(
                    "missing required source version: {relative} sha256 {sha256}"
                ))
            })?;
        let name = items.add_archive_item(
            Some(format!(
                "versions/{}-{}",
                &sha256[..16.min(sha256.len())],
                run_archive_name_part(relative.rsplit('/').next().unwrap_or(&relative))
            )),
            &relative,
            "run",
            recipe,
        )?;
        referenced.push(json!({"path":relative,"sha256":sha256,"stored":name}));
    }
    clock.lap("versions_resolve", referenced.len());
    Ok(referenced)
}

/// Governance results are computed once. A retry reads these saved items.
fn add_metric_items(
    input: &SelectInput,
    frozen: &Option<pipeline::report::FrozenInputs>,
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<Value, CaptureError> {
    let root = input.root;
    let SelectWork { items, gaps, .. } = work;
    // Governance results are computed once. A retry reads these saved items.
    let metrics = match &frozen {
        Some(frozen) => {
            // A result can quote a record, and a record can embed a plan or prompt body.
            let references =
                SnapshotReferences::new(frozen.records.iter().map(|record| &record.content));
            clock.lap("snapshot_references", frozen.records.len());
            let computed = run_archive_metrics(root, frozen)?;
            clock.lap("metrics_compute", computed.len());
            for (name, text) in computed {
                let text = references.apply(text);
                items.add_archive_item(
                    Some(format!("metrics/{name}.txt")),
                    &format!("metric:{name}"),
                    "run",
                    json!({"inline":text}),
                )?;
            }
            for gap in &frozen.missing_references {
                gaps.insert(format!(
                    "missing reference: {} from {}/{}: {}",
                    gap.reference, gap.source_scope, gap.source_id, gap.reason
                ));
            }
            json!("metrics/")
        }
        None => json!({"not_applicable":"no run is bound to this entry"}),
    };
    clock.lap("metrics_items", items.items.len());
    Ok(metrics)
}

/// Build the manifest, add the summary item, and list the items in the manifest.
fn build_manifest(
    input: &SelectInput,
    frozen: Option<&pipeline::report::FrozenInputs>,
    (code, referenced, metrics): (Value, Vec<Value>, Value),
    work: &mut SelectWork,
    clock: &mut ArchivePhaseClock,
) -> Result<Value, CaptureError> {
    let &SelectInput {
        root,
        kind,
        id,
        scope,
        terminal,
        end,
        cutoff,
        ..
    } = input;
    let mut manifest = json!({"schema_version":RUN_ARCHIVE_SCHEMA,
        "identity":{"kind":kind,"id":id},"plan":scope,"source_worktree":root,
        "outcome":terminal["outcome"],"end_unix_ms":end,"cutoff_unix_ms":cutoff,
        "gal_version":env!("CARGO_PKG_VERSION"),
        "boundary_note":"Archive cost and results recorded after the cutoff are not included.",
        "code":code,"versions":referenced,"metrics":metrics,"gaps":work.gaps});
    // The field exists only when a file was left out, so other inputs keep their bytes.
    if !work.left_out.is_empty() {
        manifest["left_out_executables"] =
            Value::Array(work.left_out.iter().map(LeftOutExecutable::entry).collect());
    }
    let usage = frozen
        .as_ref()
        .map(|frozen| frozen.observations.as_slice())
        .unwrap_or_default();
    let summary = run_archive_summary(&manifest, &mut work.timeline, usage, &work.items.items);
    work.items.add_archive_item(
        Some(RUN_ARCHIVE_SUMMARY.into()),
        "summary",
        "run",
        json!({"inline":summary}),
    )?;
    clock.lap("summary", work.items.items.len());
    manifest["items"] = serde_json::to_value(&work.items.items)
        .map_err(|error| archive_error(error.to_string()))?;
    clock.lap("manifest_items", work.items.items.len());
    clock.total(work.items.items.len());
    Ok(manifest)
}

#[cfg(test)]
mod tests;
