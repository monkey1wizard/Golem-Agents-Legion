use super::*;

/// The one execution that an archive belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArchiveIdentity {
    Run(String),
    /// Root operation of a preflight refusal chain that never bound a run.
    Entry(String),
}

impl ArchiveIdentity {
    pub(super) fn kind_and_id(&self) -> (&'static str, &str) {
        match self {
            Self::Run(run) => ("run", run),
            Self::Entry(operation) => ("entry", operation),
        }
    }

    pub(super) fn evidence_scope(&self) -> Result<String, CaptureError> {
        match self {
            Self::Run(run) => {
                correction_store_id(&json!(run))?;
                Ok(run.clone())
            }
            Self::Entry(operation) => entry_id(operation),
        }
    }
}

/// One verified archive file.
#[derive(Debug)]
pub(crate) struct RunArchive {
    pub path: PathBuf,
    pub sha256: String,
}

pub(super) const SELECTION_EVENT: &str = "archive-selection";
pub(super) const RUN_ARCHIVE_SCHEMA: u32 = 1;
pub(super) const RUN_ARCHIVE_MANIFEST: &str = "manifest.json";
pub(super) const RUN_ARCHIVE_SUMMARY: &str = "summary.md";
pub(super) const SNAPSHOT_KEYS: [&str; 2] = ["source_snapshot", "prompt_snapshot"];

pub(super) fn run_archive_git(root: &Path, args: &[&str]) -> Result<Vec<u8>, CaptureError> {
    cleanup_git(root, args)
        .ok_or_else(|| archive_error(format!("git {} failed", args.first().unwrap_or(&""))))
}

pub(super) fn run_archive_git_line(root: &Path, args: &[&str]) -> Result<String, CaptureError> {
    Ok(String::from_utf8_lossy(&run_archive_git(root, args)?)
        .trim()
        .to_owned())
}

/// The primary checkout of the repository that `common` belongs to. A candidate counts only when
/// Git reports it as its own top level with `common` as its Git directory, so a linked worktree,
/// the Git data directory and an unknown separate Git directory are never accepted.
pub(crate) fn primary_checkout_root(
    worktree: &Path,
    common: &Path,
) -> Result<PathBuf, CaptureError> {
    let common = common.canonicalize()?;
    let mut candidates = vec![worktree.to_path_buf()];
    if let Some(configured) = cleanup_git(&common, &["config", "--local", "--get", "core.worktree"])
    {
        candidates.push(common.join(String::from_utf8_lossy(&configured).trim()));
    }
    if common.file_name().is_some_and(|name| name == ".git") {
        candidates.extend(common.parent().map(Path::to_path_buf));
    }
    let mut verified = BTreeSet::new();
    for candidate in candidates {
        let Ok(candidate) = candidate.canonicalize() else {
            continue;
        };
        let reported = |flag: &str| {
            let bytes = cleanup_git(&candidate, &["rev-parse", flag])?;
            candidate
                .join(String::from_utf8_lossy(&bytes).trim())
                .canonicalize()
                .ok()
        };
        if reported("--show-toplevel").as_ref() == Some(&candidate)
            && reported("--git-dir").as_ref() == Some(&common)
        {
            verified.insert(candidate);
        }
    }
    match (verified.pop_first(), verified.is_empty()) {
        (Some(root), true) => Ok(root),
        _ => Err(archive_error(format!(
            "primary checkout path is unverified for {}",
            common.display()
        ))),
    }
}

/// Refs that keep a commit alive after the source worktree and its run records are gone. A run
/// often loses its own feature branch, so only the integration branch that the plan declares, its
/// remote copies and the tags count. The run records name no branch of their own.
pub(super) fn durable_refs(root: &Path, scope: &str) -> Result<Vec<String>, CaptureError> {
    let declared = fs::read_to_string(root.join(".dev/plans").join(format!("{scope}.prompt.md")))
        .ok()
        .and_then(|text| pipeline::support::integration_branch::declared(&text).ok())
        .unwrap_or_else(|| pipeline::support::integration_branch::DEFAULT_BRANCH.to_owned());
    let mut patterns = vec!["refs/tags".to_owned()];
    // A branch name with a glob character or a leading dash selects nothing.
    if !declared.starts_with('-') && !declared.contains(['*', '?', '[', '\\']) {
        patterns.push(format!("refs/heads/{declared}"));
        patterns.push(format!("refs/remotes/*/{declared}"));
    }
    let mut args = vec!["for-each-ref", "--format=%(refname)"];
    args.extend(patterns.iter().map(String::as_str));
    Ok(run_archive_git_line(root, &args)?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// A commit on a durable ref that holds exactly these bytes at `relative`, with the blob id.
pub(super) fn durable_version(
    root: &Path,
    refs: &[String],
    relative: &str,
    sha256: &str,
) -> Result<Option<(String, String)>, CaptureError> {
    if refs.is_empty() {
        return Ok(None);
    }
    let pathspec = format!(":(literal){relative}");
    let mut args = vec!["log", "--full-history", "--format=%H"];
    args.extend(refs.iter().map(String::as_str));
    args.extend(["--", pathspec.as_str()]);
    for commit in run_archive_git_line(root, &args)?.lines() {
        let object = format!("{commit}:{relative}");
        if cleanup_git(root, &["cat-file", "blob", &object])
            .is_some_and(|bytes| digest_bytes(&bytes) == sha256)
        {
            let blob = run_archive_git_line(root, &["rev-parse", &object])?;
            return Ok(Some((commit.to_owned(), blob)));
        }
    }
    Ok(None)
}

pub(super) fn run_archive_diff(
    root: &Path,
    base: &str,
    end: &str,
) -> Result<Vec<u8>, CaptureError> {
    run_archive_git(
        root,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &format!("{base}..{end}"),
        ],
    )
}

/// A record without its embedded plan and prompt bodies. Each body is listed as a version.
pub(super) fn strip_snapshots(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                match value.as_str() {
                    Some(text) if SNAPSHOT_KEYS.contains(&key.as_str()) => {
                        *value = json!({"version_sha256":digest_bytes(text.as_bytes())});
                    }
                    _ => strip_snapshots(value),
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(strip_snapshots),
        _ => {}
    }
}

pub(super) fn snapshot_texts<'a>(
    value: &'a Value,
    found: &mut Vec<(String, &'a str)>,
    pointer: &str,
) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match value.as_str() {
                    Some(text) if SNAPSHOT_KEYS.contains(&key.as_str()) => {
                        found.push((child, text));
                    }
                    _ => snapshot_texts(value, found, &child),
                }
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                snapshot_texts(value, found, &format!("{pointer}/{index}"));
            }
        }
        _ => {}
    }
}

/// The unredacted bytes that one saved recipe stands for. A retry reads them again.
pub(super) fn recipe_bytes(
    common: &Path,
    root: &Path,
    recipe: &Value,
) -> Result<Vec<u8>, CaptureError> {
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| archive_error("malformed archive recipe"))
    };
    if let Some(inline) = recipe["inline"].as_str() {
        return Ok(inline.as_bytes().to_vec());
    }
    if let Some(path) = recipe["file"].as_str() {
        let path = Path::new(path);
        check_archive_path(path)?;
        return fs::read(path).map_err(|error| {
            archive_error(format!(
                "missing required source: {}: {error}",
                path.display()
            ))
        });
    }
    if recipe["record"].is_array() || recipe["snapshot"].is_array() {
        let snapshot = recipe["snapshot"].is_array();
        let parts = &recipe[if snapshot { "snapshot" } else { "record" }];
        let record = EvidenceStore::open(common)?.read(&text(&parts[0])?, &text(&parts[1])?)?;
        let mut value =
            serde_json::to_value(&record).map_err(|error| archive_error(error.to_string()))?;
        if snapshot {
            return value
                .pointer(&text(&parts[2])?)
                .and_then(Value::as_str)
                .map(|body| body.as_bytes().to_vec())
                .ok_or_else(|| archive_error("missing recorded snapshot"));
        }
        strip_snapshots(&mut value);
        return serde_json::to_vec_pretty(&value).map_err(|error| archive_error(error.to_string()));
    }
    if recipe["diff"].is_array() {
        let parts = &recipe["diff"];
        return run_archive_diff(root, &text(&parts[0])?, &text(&parts[1])?);
    }
    if let Some(object) = recipe["blob"].as_str() {
        return run_archive_git(root, &["cat-file", "blob", object]);
    }
    Err(archive_error("malformed archive recipe"))
}

/// Whether the environment asks for archive phase timing on standard error.
pub(super) fn archive_timing_from_env() -> bool {
    std::env::var_os("GAL_ARCHIVE_TIMING").is_some_and(|value| value == "1")
}

/// Whether `GAL_ARCHIVE_TIMING=1` asks for archive phase timing. The environment is read once.
pub(super) fn archive_timing_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(archive_timing_from_env)
}

/// The current instant, only when archive timing is on.
pub(super) fn archive_timing_stamp() -> Option<Instant> {
    archive_timing_enabled().then(Instant::now)
}

/// Adds the time since `since` to `total`. Does nothing when timing is off.
pub(super) fn archive_timing_add(total: &mut Duration, since: Option<Instant>) {
    if let Some(since) = since {
        *total += since.elapsed();
    }
}

/// Reports consecutive archive phases on standard error, each measured from the end of the one
/// before. It prints nothing and reads no clock when archive timing is off.
pub(super) struct ArchivePhaseClock {
    scope: &'static str,
    started: Option<Instant>,
    last: Option<Instant>,
}

impl ArchivePhaseClock {
    pub(super) fn start(scope: &'static str) -> Self {
        let now = archive_timing_stamp();
        Self {
            scope,
            started: now,
            last: now,
        }
    }

    /// Ends the phase `name`, which handled `items` items, and starts the next one.
    pub(super) fn lap(&mut self, name: &str, items: usize) {
        if let Some(last) = self.last {
            let now = Instant::now();
            eprintln!(
                "archive-timing scope={} phase={name} elapsed_ms={} items={items}",
                self.scope,
                now.duration_since(last).as_millis()
            );
            self.last = Some(now);
        }
    }

    /// Reports the time since the clock started.
    pub(super) fn total(&self, items: usize) {
        if let Some(started) = self.started {
            eprintln!(
                "archive-timing scope={} phase=total elapsed_ms={} items={items}",
                self.scope,
                started.elapsed().as_millis()
            );
        }
    }
}

/// Time spent inside `ArchiveItems::insert_prepared`, split by the steps whose cost can grow with
/// the number of items.
#[derive(Default)]
pub(super) struct InsertTiming {
    calls: usize,
    /// Building the origin value.
    origin: Duration,
    /// Choosing the item name, including the `files_by_sha256` lookup.
    name: Duration,
    /// The name collision check, the item entry and the `files_by_sha256` update.
    entry: Duration,
    /// The duplicate origin check and the push.
    origins: Duration,
    /// Only the duplicate origin check, including building its key.
    contains: Duration,
    /// The longest origin list seen.
    max_origins: usize,
    /// The name of the first item whose origin list reached `max_origins`.
    max_origins_item: String,
}

impl InsertTiming {
    fn fields(&self) -> String {
        format!(
            "insert_calls={} insert_origin_ms={} insert_name_ms={} insert_entry_ms={} \
             insert_origins_ms={} insert_contains_ms={} insert_max_origins={} \
             insert_max_origins_item={:?}",
            self.calls,
            self.origin.as_millis(),
            self.name.as_millis(),
            self.entry.as_millis(),
            self.origins.as_millis(),
            self.contains.as_millis(),
            self.max_origins,
            self.max_origins_item
        )
    }
}

/// Time spent in the parts of the pending walk in `select_run_archive`.
#[derive(Default)]
pub(super) struct PendingWalkTiming {
    /// Paths popped from the pending list.
    pub(super) popped: usize,
    /// Files inserted as archive items.
    pub(super) files: usize,
    /// Read-ahead batches.
    pub(super) batches: usize,
    /// Paths read ahead in all batches.
    pub(super) batch_paths: usize,
    /// The skip checks at the top of the loop, including `excluded_run_source`.
    pub(super) skip: Duration,
    /// The `exists` checks for recorded and host-removed paths.
    pub(super) exists: Duration,
    /// Choosing the next batch from the pending list.
    pub(super) batch_select: Duration,
    /// The wall-clock time of the parallel read-ahead.
    pub(super) read_ahead: Duration,
    pub(super) insert: Duration,
    pub(super) registered: Duration,
}

impl PendingWalkTiming {
    pub(super) fn fields(&self, total: Duration) -> String {
        let measured = self.skip
            + self.exists
            + self.batch_select
            + self.read_ahead
            + self.insert
            + self.registered;
        format!(
            "popped={} files={} batches={} batch_paths={} elapsed_ms={} skip_ms={} exists_ms={} \
             batch_select_ms={} read_ahead_ms={} insert_ms={} registered_ms={} other_ms={}",
            self.popped,
            self.files,
            self.batches,
            self.batch_paths,
            total.as_millis(),
            self.skip.as_millis(),
            self.exists.as_millis(),
            self.batch_select.as_millis(),
            self.read_ahead.as_millis(),
            self.insert.as_millis(),
            self.registered.as_millis(),
            total.saturating_sub(measured).as_millis()
        )
    }
}

/// Items of one archive while they are collected. Equal packaged bytes are stored once, and each
/// origin keeps its own entry.
pub(super) struct ArchiveItems<'a> {
    common: &'a Path,
    root: &'a Path,
    pub(super) items: BTreeMap<String, Value>,
    /// For each packaged digest, the first `files/` item name in `items` order that holds it.
    /// Items are only ever inserted, and an item's `sha256` never changes after insertion, so
    /// keeping the smallest name per digest at each insertion is enough.
    pub(super) files_by_sha256: HashMap<String, String>,
    /// For each item name, the `origin_key` of every origin in its `origins` list. It answers
    /// the duplicate origin check without comparing against every origin of the item.
    origin_keys: HashMap<String, HashSet<String>>,
    /// Present only when archive timing is on.
    timing: Option<InsertTiming>,
}

/// A text that is equal for two values exactly when the values are equal under `Value`'s `==`.
///
/// Each part is self-delimiting: strings are JSON-quoted, numbers carry a kind tag and end at a
/// structural character, and objects list their keys in sorted order, so key order never matters,
/// as with map equality. Numbers follow `Number`'s equality: a non-negative integer, a negative
/// integer and a float are never equal to each other, and floats compare as `f64`, where `-0.0`
/// equals `0.0`. JSON numbers are never NaN.
pub(super) fn origin_key(value: &Value) -> String {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Null => out.push('n'),
            Value::Bool(true) => out.push('t'),
            Value::Bool(false) => out.push('f'),
            Value::Number(number) => {
                if let Some(unsigned) = number.as_u64() {
                    out.push_str(&format!("u{unsigned}"));
                } else if let Some(signed) = number.as_i64() {
                    out.push_str(&format!("i{signed}"));
                } else {
                    let float = number.as_f64().unwrap_or_default();
                    let float = if float == 0.0 { 0.0 } else { float };
                    out.push_str(&format!("d{}", float.to_bits()));
                }
            }
            Value::String(text) => write_quoted(text, out),
            Value::Array(values) => {
                out.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(value, out);
                }
                out.push(']');
            }
            Value::Object(fields) => {
                let mut sorted: Vec<_> = fields.iter().collect();
                sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
                out.push('{');
                for (index, (key, value)) in sorted.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_quoted(key, out);
                    out.push(':');
                    write(value, out);
                }
                out.push('}');
            }
        }
    }
    fn write_quoted(text: &str, out: &mut String) {
        out.push('"');
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c => out.push(c),
            }
        }
        out.push('"');
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

impl<'a> ArchiveItems<'a> {
    pub(super) fn new(common: &'a Path, root: &'a Path) -> Self {
        Self {
            common,
            root,
            items: BTreeMap::new(),
            files_by_sha256: HashMap::new(),
            origin_keys: HashMap::new(),
            timing: archive_timing_enabled().then(InsertTiming::default),
        }
    }

    /// The insertion timing fields, or an empty text when archive timing is off.
    pub(super) fn timing_fields(&self) -> String {
        self.timing
            .as_ref()
            .map(InsertTiming::fields)
            .unwrap_or_default()
    }

    /// The first `files/` item, in name order, whose packaged digest is `sha256`.
    pub(super) fn files_item_with(&self, sha256: &str) -> Option<&String> {
        self.files_by_sha256.get(sha256)
    }

    pub(super) fn add_archive_item(
        &mut self,
        name: Option<String>,
        label: &str,
        membership: &str,
        recipe: Value,
    ) -> Result<String, CaptureError> {
        let prepared = prepare_archive_item(self.common, self.root, label, &recipe)?;
        self.insert_prepared(name, label, membership, recipe, prepared)
    }

    /// Inserts an item whose bytes were already read and sealed. Insertion order decides shared
    /// `files/` names, so callers insert in the order of the sequential walk.
    pub(super) fn insert_prepared(
        &mut self,
        name: Option<String>,
        label: &str,
        membership: &str,
        recipe: Value,
        prepared: PreparedItem,
    ) -> Result<String, CaptureError> {
        let PreparedItem {
            sha256,
            length,
            original_sha256,
            original_length,
        } = prepared;
        let timed = self.timing.is_some();
        let stamp = || timed.then(Instant::now);
        let mut spent = [Duration::ZERO; 4];
        let mut since = stamp();
        let origin = json!({"source":label,"membership":membership,
            "original_sha256":original_sha256,"original_length":original_length,
            "recipe":recipe});
        archive_timing_add(&mut spent[0], since);
        since = stamp();
        let name = match name {
            Some(name) => name,
            None => match self.files_item_with(&sha256) {
                Some(name) => name.clone(),
                None => format!(
                    "files/{}-{}",
                    &sha256[..16],
                    run_archive_name_part(label.rsplit(['/', '\\']).next().unwrap_or(label))
                ),
            },
        };
        archive_timing_add(&mut spent[1], since);
        since = stamp();
        let inserted = !self.items.contains_key(&name);
        let item = self
            .items
            .entry(name.clone())
            .or_insert_with(|| json!({"sha256":sha256,"length":length,"origins":[]}));
        if inserted && name.starts_with("files/") {
            match self.files_by_sha256.entry(sha256.clone()) {
                std::collections::hash_map::Entry::Vacant(first) => {
                    first.insert(name.clone());
                }
                std::collections::hash_map::Entry::Occupied(mut first) => {
                    if name < *first.get() {
                        first.insert(name.clone());
                    }
                }
            }
        }
        if item["sha256"] != sha256.as_str() {
            return Err(archive_error(format!("two sources share the name {name}")));
        }
        archive_timing_add(&mut spent[2], since);
        since = stamp();
        let mut origin_count = 0;
        let mut contains = Duration::ZERO;
        if let Some(origins) = item["origins"].as_array_mut() {
            let checked = stamp();
            // Same answer as `origins.contains(&origin)`: the keys of this item are exactly the
            // keys of its origins, and `origin_key` is equal exactly when the values are equal.
            let known = !self
                .origin_keys
                .entry(name.clone())
                .or_default()
                .insert(origin_key(&origin));
            archive_timing_add(&mut contains, checked);
            if !known {
                origins.push(origin);
            }
            origin_count = origins.len();
        }
        archive_timing_add(&mut spent[3], since);
        if let Some(timing) = self.timing.as_mut() {
            timing.calls += 1;
            timing.origin += spent[0];
            timing.name += spent[1];
            timing.entry += spent[2];
            timing.origins += spent[3];
            timing.contains += contains;
            if origin_count > timing.max_origins {
                timing.max_origins = origin_count;
                timing.max_origins_item.clone_from(&name);
            }
        }
        Ok(name)
    }
}

/// The order-free part of one archive item: the digest and length of its sealed bytes and of its
/// original bytes. Preparing an item reads and redacts its source and depends on no other item,
/// so independent items can be prepared in parallel and then inserted in their sequential order.
pub(super) struct PreparedItem {
    pub(super) sha256: String,
    pub(super) length: usize,
    pub(super) original_sha256: Option<String>,
    pub(super) original_length: usize,
}

pub(super) fn prepare_archive_item(
    common: &Path,
    root: &Path,
    label: &str,
    recipe: &Value,
) -> Result<PreparedItem, CaptureError> {
    let raw = recipe_bytes(common, root, recipe)?;
    let sealed = archived_source(SourceClass::Live, Path::new(label), &raw)?;
    let body = sealed.content.unwrap_or_default().into_bytes();
    Ok(PreparedItem {
        sha256: digest_bytes(&body),
        length: body.len(),
        original_sha256: sealed.original_sha256,
        original_length: sealed.original_length,
    })
}

/// Applies `work` to every input on the available cores and returns the results in input order.
/// Each input is handled exactly once and keeps its own result, so a caller that consumes the
/// results in order reports the same first error as a sequential loop. Workers take the next
/// unclaimed input, so one slow input does not hold back a fixed share of the others.
pub(super) fn parallel_map<T: Sync, R: Send>(
    inputs: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    parallel_map_workers(cores, inputs, work)
}

/// `parallel_map` on at most `cores` workers. One worker runs the inputs in order on this thread.
pub(super) fn parallel_map_workers<T: Sync, R: Send>(
    cores: usize,
    inputs: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let workers = cores.min(inputs.len());
    if workers <= 1 {
        return inputs.iter().map(work).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (next, work) = (&next, &work);
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(move || {
                    let mut results = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(input) = inputs.get(index) else {
                            return results;
                        };
                        results.push((index, work(input)));
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// One run source read ahead of the sequential walk in `select_run_archive`. A failed read keeps
/// its error until the walk reaches the path.
pub(super) struct PendingSource {
    pub(super) read: Result<PendingRead, CaptureError>,
}

/// The order-free results of one readable pending source. Each field holds what the sequential
/// walk would compute from the same bytes, and every error stays unreported until the walk
/// reaches the step that would have raised it.
pub(super) struct PendingRead {
    /// The text names the own run.
    pub(super) names_own: bool,
    /// The text names no own run but another run of the same receipt location.
    pub(super) foreign: bool,
    /// The digest of the raw bytes, only for a `.prompt.bak` source.
    pub(super) prompt_backup_sha256: Option<String>,
    pub(super) prepared: Result<PreparedItem, CaptureError>,
    /// The parsed JSON. Absent for captured process output, for bytes that are no JSON, and
    /// when the walk never parses the source: a foreign file, a `.prompt.bak` source, or an item
    /// that failed to prepare.
    pub(super) parsed: Option<Value>,
    /// The host close that a parsed host attempt manifest proves. Present only when `parsed` is
    /// present and the archive belongs to a run.
    pub(super) cleaned: Option<Result<Option<CleanedHostArtifacts>, CaptureError>>,
}

/// The run context that the order-free part of the pending walk needs.
pub(super) struct PendingContext<'a> {
    pub(super) own_run: Option<&'a str>,
    pub(super) others: &'a [String],
    pub(super) scope: &'a str,
}

/// How many pending run sources one parallel read-ahead takes per worker. A bound keeps memory
/// near the sequential walk's instead of holding every pending source at once.
pub(super) const PENDING_BATCH_PER_WORKER: usize = 32;

/// Reads, seals, attributes and parses one pending source, as the sequential walk would.
pub(super) fn read_pending_source(
    common: &Path,
    root: &Path,
    context: &PendingContext<'_>,
    path: &Path,
) -> PendingSource {
    let recipe = json!({"file":path});
    let read = recipe_bytes(common, root, &recipe).map(|raw| {
        let text = String::from_utf8_lossy(&raw);
        let names_own = context.own_run.is_some_and(|run| text.contains(run));
        let foreign = !names_own && context.others.iter().any(|run| text.contains(run.as_str()));
        let prompt_backup = path.to_string_lossy().ends_with(".prompt.bak");
        let prepared = prepare_archive_item(common, root, &run_archive_label(root, path), &recipe);
        let parsed =
            if foreign || prompt_backup || prepared.is_err() || captured_process_output(path) {
                None
            } else {
                serde_json::from_slice::<Value>(&raw).ok()
            };
        let cleaned = parsed
            .as_ref()
            .and(context.own_run)
            .map(|run| cleaned_host_artifacts(path, &raw, root, run, context.scope));
        PendingRead {
            names_own,
            foreign,
            prompt_backup_sha256: prompt_backup.then(|| digest_bytes(&raw)),
            prepared,
            parsed,
            cleaned,
        }
    });
    PendingSource { read }
}

/// Reads and seals `paths` in parallel. Excluded paths are left out, because the walk skips them
/// without reading. Every other path keeps its own result, error included, until the walk uses it.
pub(super) fn read_pending_sources(
    common: &Path,
    root: &Path,
    context: &PendingContext<'_>,
    paths: &[PathBuf],
) -> Vec<(PathBuf, PendingSource)> {
    let sources = parallel_map(paths, |path| {
        (!excluded_run_source(root, path)).then(|| read_pending_source(common, root, context, path))
    });
    paths
        .iter()
        .cloned()
        .zip(sources)
        .filter_map(|(path, source)| source.map(|source| (path, source)))
        .collect()
}

/// An in-package name for a source: relative to the worktree, or only the file name outside it.
pub(super) fn run_archive_label(root: &Path, path: &Path) -> String {
    match comparable_path(path).strip_prefix(comparable_path(root)) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) if path.is_relative() => path.to_string_lossy().replace('\\', "/"),
        Err(_) => format!(
            "external:{}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
    }
}

/// A file name part that is safe on every platform.
pub(super) fn run_archive_name_part(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') => c,
            _ => '-',
        })
        .take(80)
        .collect()
}

/// Whether a path below a run scope is never evidence: lock nodes, caches, build directories,
/// test evidence indexes and nested checkouts.
pub(super) fn excluded_run_source(root: &Path, path: &Path) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let names: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if names.iter().any(|name| {
        matches!(
            name.as_str(),
            ".operation-custody"
                | ".operation-custody.lock"
                | ".coordinator-revision-lock"
                | ".lock"
                | "cache"
                | ".cache"
                | "node_modules"
                | "target"
                | "test-evidence"
        ) || name.starts_with("cargo-target")
    }) {
        return true;
    }
    path.ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor.starts_with(root) && *ancestor != root)
        .any(|ancestor| ancestor.join(".git").exists())
}

pub(super) fn run_scope_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeSet<PathBuf>,
) -> Result<(), CaptureError> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    run_scope_files_workers(cores, root, directory, files)
}

/// `run_scope_files` that lists the directories of one level on at most `cores` workers. The files
/// land in one ordered set, so the result does not depend on the worker count. Every failure still
/// refuses. When two directories fail in one run, the error reported may be either of the two.
pub(super) fn run_scope_files_workers(
    cores: usize,
    root: &Path,
    directory: &Path,
    files: &mut BTreeSet<PathBuf>,
) -> Result<(), CaptureError> {
    let mut level = vec![directory.to_path_buf()];
    while !level.is_empty() {
        let listed = parallel_map_workers(cores, &level, |directory| {
            list_scope_directory(root, directory)
        });
        let mut next = Vec::new();
        for result in listed {
            let (found, directories) = result?;
            files.extend(found);
            next.extend(directories);
        }
        level = next;
    }
    Ok(())
}

/// The files and the directories to descend into directly below `directory`.
fn list_scope_directory(
    root: &Path,
    directory: &Path,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), CaptureError> {
    check_archive_path(directory)?;
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()));
        }
        Err(error) => return Err(error.into()),
    };
    let (mut found, mut directories) = (Vec::new(), Vec::new());
    for entry in listing {
        let path = entry?.path();
        if excluded_run_source(root, &path) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if linked_metadata(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if !path.join(".git").exists() {
                directories.push(path);
            }
        } else {
            found.push(path);
        }
    }
    Ok((found, directories))
}

/// Whether the leading bytes are an executable header: MZ, ELF, or a Mach-O or universal magic.
fn executable_header(head: &[u8]) -> bool {
    head.starts_with(b"MZ")
        || head.starts_with(b"\x7fELF")
        || [
            [0xfe, 0xed, 0xfa, 0xce],
            [0xfe, 0xed, 0xfa, 0xcf],
            [0xce, 0xfa, 0xed, 0xfe],
            [0xcf, 0xfa, 0xed, 0xfe],
            [0xca, 0xfe, 0xba, 0xbe],
        ]
        .iter()
        .any(|magic| head.starts_with(magic))
}

/// One executable copy that the archive left out of the scope. The archive holds none of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LeftOutExecutable {
    pub(super) path: PathBuf,
    pub(super) label: String,
    pub(super) sha256: String,
    pub(super) length: usize,
}

impl LeftOutExecutable {
    /// The entry that the saved selection keeps. A later archive of the same scope leaves out the
    /// file at `path` only while its bytes still have this digest and length.
    pub(super) fn entry(&self) -> Value {
        json!({"path":self.path,"label":self.label,"sha256":self.sha256,"length":self.length})
    }
}

/// Removes from `files` every executable copy under a `test-runs` directory that no record
/// names, and returns what it removed, in path order. A path below `root` counts
/// as under `test-runs` when a segment equals it, ignoring case. A registered path is never
/// removed, and `registered` is compared through `comparable_path` on both sides. This is a
/// byte and record rule, so it lives apart from the path rule `excluded_run_source`.
pub(super) fn left_out_test_run_binaries(
    root: &Path,
    files: &mut BTreeSet<PathBuf>,
    registered: &BTreeSet<PathBuf>,
) -> Vec<LeftOutExecutable> {
    use std::io::Read;
    let named: BTreeSet<PathBuf> = registered
        .iter()
        .map(|path| comparable_path(path))
        .collect();
    let candidates: Vec<&PathBuf> = files
        .iter()
        .filter(|path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .components()
                .any(|part| {
                    part.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("test-runs")
                })
                && !named.contains(&comparable_path(path))
        })
        .collect();
    let verdicts = parallel_map(&candidates, |path| {
        let mut head = Vec::with_capacity(4);
        let Ok(file) = fs::File::open(path) else {
            return false;
        };
        file.take(4).read_to_end(&mut head).is_ok() && executable_header(&head)
    });
    let removed: Vec<PathBuf> = candidates
        .into_iter()
        .zip(verdicts)
        .filter(|(_, executable)| *executable)
        .map(|(path, _)| path.clone())
        .collect();
    for path in &removed {
        files.remove(path);
    }
    removed
        .into_iter()
        .filter_map(|path| {
            let bytes = fs::read(&path).ok()?;
            Some(LeftOutExecutable {
                label: run_archive_label(root, &path),
                sha256: digest_bytes(&bytes),
                length: bytes.len(),
                path,
            })
        })
        .collect()
}

/// How many leading bytes of a scope file the fast binary screen reads.
pub(super) const BINARY_SCREEN_BYTES: usize = 8 * 1024;

/// Refuses a scope that holds a file with a NUL byte in its first `BINARY_SCREEN_BYTES`, before
/// the long pending walk. Every marked path is named with its size, in path order. A file that
/// cannot be read is left to the later full check, which reports it with its own error.
pub(super) fn screen_scope_binaries(files: &BTreeSet<PathBuf>) -> Result<(), CaptureError> {
    use std::io::Read;
    let paths: Vec<&PathBuf> = files.iter().collect();
    let marked = parallel_map(&paths, |path| {
        let mut head = Vec::with_capacity(BINARY_SCREEN_BYTES);
        let file = fs::File::open(path).ok()?;
        file.take(BINARY_SCREEN_BYTES as u64)
            .read_to_end(&mut head)
            .ok()?;
        if !head.contains(&0) {
            return None;
        }
        let size = fs::metadata(path).map_or(head.len() as u64, |meta| meta.len());
        Some(format!(
            "non-text archive source: {} ({size} bytes)",
            path.display()
        ))
    });
    let lines: Vec<String> = marked.into_iter().flatten().collect();
    if lines.is_empty() {
        return Ok(());
    }
    Err(archive_error(lines.join("\n")))
}

/// One recorded or current version of a plan or prompt.
pub(super) struct PlanVersion {
    pub(super) path: PathBuf,
    pub(super) sha256: String,
    /// Where the bytes still exist outside durable history.
    pub(super) recipe: Option<Value>,
}

/// Observation records name the receipts that a preflight or handback is expected to write. A
/// refused execution may never write one, so an absent expectation is a gap, not a lost source.
pub(super) fn drop_unwritten_receipts(
    root: &Path,
    record: &EvidenceRecord,
    content: &mut Value,
    gaps: &mut BTreeSet<String>,
) {
    if !matches!(
        record.source_kind.as_str(),
        "verification-expected" | "transition"
    ) {
        return;
    }
    let mut written = |path: &Value| {
        let Some(path) = path.as_str().filter(|path| !path.is_empty()) else {
            return true;
        };
        if root.join(path).exists() {
            return true;
        }
        gaps.insert(format!(
            "expected receipt was never written: {}",
            run_archive_label(root, Path::new(path))
        ));
        false
    };
    let Some(fields) = content.as_object_mut() else {
        return;
    };
    if fields
        .get("receipt_path")
        .is_some_and(|path| !written(path))
    {
        fields.remove("receipt_path");
    }
    if let Some(Value::Array(paths)) = fields.get_mut("required_receipts") {
        paths.retain(|path| written(path));
    }
}

#[cfg(test)]
mod tests;
