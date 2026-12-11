use super::*;

/// Proof schema written by this binary. Schema 1 proofs stay readable with their original digest.
pub(super) const ARCHIVE_SCHEMA: u32 = 2;
/// Schema of a boundary proof of a retired run. It reuses the terminal ZIP, so its items carry
/// digests only and later bodies stay in `EvidenceStore`.
pub(super) const BOUNDARY_SCHEMA: u32 = 3;
/// Event identity of the reused ZIP in the evidence entry of a boundary.
pub(super) const BOUNDARY_ARCHIVE_EVENT: &str = "boundary-archive";

/// Whether an archived item holds the current file, one earlier recorded version of it, or the
/// description of an auxiliary link node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceClass {
    Live,
    Historical,
    Link,
}

impl SourceClass {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Historical => "historical",
            Self::Link => "link",
        }
    }
}

/// Recorded earlier versions, identified by path and original SHA-256.
pub(super) type HistoricalSources = BTreeMap<(PathBuf, String), Vec<u8>>;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ArchivedSource {
    pub(super) class: SourceClass,
    pub(super) path: PathBuf,
    pub(super) original_sha256: Option<String>,
    pub(super) original_length: usize,
    pub(super) content: Option<String>,
    pub(super) archived_sha256: Option<String>,
}

pub(super) struct ArchiveProof {
    pub(super) schema_version: u32,
    pub(super) run_id: String,
    pub(super) source_worktree: PathBuf,
    pub(super) boundary: String,
    pub(super) plan: PathBuf,
    pub(super) scope: String,
    pub(super) source_set_id: String,
    pub(super) terminal_operation_id: String,
    pub(super) prior_proof: Option<String>,
    pub(super) redaction_rule_version: String,
    pub(super) redaction_scope: String,
    pub(super) closure_markers: BTreeMap<PathBuf, String>,
    pub(super) archive_set: Vec<ArchivedSource>,
    pub(super) to_delete_set: BTreeSet<PathBuf>,
    pub(super) collector_versions: Value,
}

impl ArchiveProof {
    pub(super) fn to_value(&self) -> Value {
        let sources: Vec<_> = self
            .archive_set
            .iter()
            .map(|source| {
                let mut item = json!({
                    "path":source.path,"original_sha256":source.original_sha256,
                    "original_length":source.original_length,"content":source.content,
                    "archived_sha256":source.archived_sha256
                });
                if self.schema_version >= ARCHIVE_SCHEMA {
                    item["class"] = json!(source.class.label());
                }
                item
            })
            .collect();
        json!({"schema_version":self.schema_version,"run_id":self.run_id,
            "source_worktree":self.source_worktree,"boundary":self.boundary,"plan":self.plan,
            "scope":self.scope,"source_set_id":self.source_set_id,"terminal_operation_id":self.terminal_operation_id,
            "prior_proof":self.prior_proof,"redaction_rule_version":self.redaction_rule_version,
            "redaction_scope":self.redaction_scope,"closure_markers":self.closure_markers,
            "archive_set":sources,"to_delete_set":self.to_delete_set,"collector_versions":self.collector_versions})
    }

    pub(super) fn from_value(value: Value) -> Result<Self, CaptureError> {
        let string = |key| {
            value[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| archive_error(format!("missing proof field {key}")))
        };
        let paths = |key| {
            serde_json::from_value::<PathBuf>(value[key].clone())
                .map_err(|error| archive_error(error.to_string()))
        };
        let sources = value["archive_set"]
            .as_array()
            .ok_or_else(|| archive_error("missing archive set"))?;
        let schema_version = value["schema_version"]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|version| (1..=BOUNDARY_SCHEMA).contains(version))
            .ok_or_else(|| archive_error("invalid archive schema"))?;
        let mut archive_set = Vec::new();
        for source in sources {
            let class = match (schema_version, source.get("class")) {
                (1, None) => SourceClass::Live,
                (ARCHIVE_SCHEMA | BOUNDARY_SCHEMA, Some(Value::String(label)))
                    if label == "live" =>
                {
                    SourceClass::Live
                }
                (ARCHIVE_SCHEMA | BOUNDARY_SCHEMA, Some(Value::String(label)))
                    if label == "historical" =>
                {
                    SourceClass::Historical
                }
                (ARCHIVE_SCHEMA | BOUNDARY_SCHEMA, Some(Value::String(label)))
                    if label == "link" =>
                {
                    SourceClass::Link
                }
                _ => return Err(archive_error("unknown archive source class")),
            };
            let optional = |key| match &source[key] {
                Value::Null => Ok(None),
                Value::String(value) => Ok(Some(value.clone())),
                _ => Err(archive_error("malformed archive source")),
            };
            archive_set.push(ArchivedSource {
                class,
                path: serde_json::from_value(source["path"].clone())
                    .map_err(|error| archive_error(error.to_string()))?,
                original_sha256: optional("original_sha256")?,
                original_length: source["original_length"]
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or_else(|| archive_error("invalid archive length"))?,
                content: optional("content")?,
                archived_sha256: optional("archived_sha256")?,
            });
        }
        if schema_version >= ARCHIVE_SCHEMA {
            for (source, item) in sources.iter().zip(&archive_set) {
                check_archive_item(source, item, schema_version == BOUNDARY_SCHEMA)?;
            }
        }
        Ok(Self {
            schema_version,
            run_id: string("run_id")?,
            source_worktree: paths("source_worktree")?,
            boundary: string("boundary")?,
            plan: paths("plan")?,
            scope: string("scope")?,
            source_set_id: string("source_set_id")?,
            terminal_operation_id: string("terminal_operation_id")?,
            prior_proof: value["prior_proof"].as_str().map(str::to_owned),
            redaction_rule_version: string("redaction_rule_version")?,
            redaction_scope: string("redaction_scope")?,
            closure_markers: serde_json::from_value(value["closure_markers"].clone())
                .map_err(|error| archive_error(error.to_string()))?,
            archive_set,
            to_delete_set: serde_json::from_value(value["to_delete_set"].clone())
                .map_err(|error| archive_error(error.to_string()))?,
            collector_versions: value["collector_versions"].clone(),
        })
    }
}

/// Refuses a schema 2 item with unknown fields or fields that contradict its class.
pub(super) fn check_archive_item(
    value: &Value,
    item: &ArchivedSource,
    stripped: bool,
) -> Result<(), CaptureError> {
    const FIELDS: [&str; 6] = [
        "class",
        "path",
        "original_sha256",
        "original_length",
        "content",
        "archived_sha256",
    ];
    if value
        .as_object()
        .is_none_or(|fields| fields.keys().any(|key| !FIELDS.contains(&key.as_str())))
    {
        return Err(archive_error("unknown archive source field"));
    }
    // A boundary proof keeps the content of link descriptors only.
    let body = stripped && item.class != SourceClass::Link;
    if body && item.content.is_some() {
        return Err(archive_error("contradictory archive source"));
    }
    let present = [
        item.original_sha256.is_some(),
        if body {
            item.original_sha256.is_some()
        } else {
            item.content.is_some()
        },
        item.archived_sha256.is_some(),
    ];
    let complete = present.iter().all(|present| *present);
    // Only a live item may record that its file is absent.
    let absent = item.class == SourceClass::Live
        && present.iter().all(|present| !present)
        && item.original_length == 0;
    if !complete && !absent {
        return Err(archive_error("contradictory archive source"));
    }
    if item.class == SourceClass::Link {
        let descriptor: Value = serde_json::from_str(item.content.as_deref().unwrap_or_default())
            .map_err(|_| archive_error("unknown link descriptor"))?;
        if descriptor.as_object().is_none_or(|fields| {
            fields.len() != 3
                || !descriptor["target"].is_string()
                || !descriptor["lossy"].is_boolean()
                || !descriptor["link_kind"]
                    .as_str()
                    .is_some_and(|kind| LINK_KINDS.contains(&kind))
        }) {
            return Err(archive_error("unknown link descriptor"));
        }
    }
    Ok(())
}

pub(super) const LINK_KINDS: [&str; 4] = [
    "unix-symlink",
    "windows-file-symlink",
    "windows-dir-symlink",
    "windows-junction",
];

/// One link node as read from the file system without following it.
pub(crate) struct LinkNode {
    pub(super) kind: &'static str,
    target: PathBuf,
}

impl LinkNode {
    pub(super) fn target_bytes(&self) -> Vec<u8> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            self.target
                .as_os_str()
                .encode_wide()
                .flat_map(u16::to_le_bytes)
                .collect()
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::ffi::OsStrExt;
            self.target.as_os_str().as_bytes().to_vec()
        }
    }

    pub(super) fn original_digest(&self) -> String {
        let mut bytes = self.kind.as_bytes().to_vec();
        bytes.push(0);
        bytes.extend(self.target_bytes());
        digest_bytes(&bytes)
    }

    pub(super) fn archived(&self, path: &Path) -> Result<ArchivedSource, CaptureError> {
        let mut descriptor = json!({"link_kind":self.kind,"target":self.target.to_string_lossy(),
            "lossy":self.target.to_str().is_none()});
        redact_archive_value(&mut descriptor);
        let content = String::from_utf8(archive_json(&descriptor)?)
            .map_err(|error| archive_error(error.to_string()))?;
        Ok(ArchivedSource {
            class: SourceClass::Link,
            path: path.to_path_buf(),
            original_sha256: Some(self.original_digest()),
            original_length: self.target_bytes().len(),
            archived_sha256: Some(digest_bytes(content.as_bytes())),
            content: Some(content),
        })
    }

    /// Removes the node itself. The target is never opened.
    pub(crate) fn remove(&self, path: &Path) -> std::io::Result<()> {
        // `std` removes a directory link without a shell, so a link name cannot add commands.
        if matches!(self.kind, "windows-dir-symlink" | "windows-junction") {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    }
}

pub(crate) fn linked_metadata(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub(super) fn link_kind(path: &Path) -> Result<&'static str, CaptureError> {
    #[cfg(windows)]
    {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES,
        };
        const SYMLINK_TAG: u32 = 0xA000_000C;
        const JUNCTION_TAG: u32 = 0xA000_0003;
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let mut info = FILE_ATTRIBUTE_TAG_INFO {
            FileAttributes: 0,
            ReparseTag: 0,
        };
        // SAFETY: the handle is open and `info` is a writable buffer of the stated size.
        let read = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let directory = file.metadata()?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        match info.ReparseTag {
            SYMLINK_TAG if directory => Ok("windows-dir-symlink"),
            SYMLINK_TAG => Ok("windows-file-symlink"),
            JUNCTION_TAG => Ok("windows-junction"),
            tag => Err(archive_error(format!(
                "unsupported reparse point {tag:#010x}: {}",
                path.display()
            ))),
        }
    }
    #[cfg(not(windows))]
    {
        if fs::symlink_metadata(path)?.file_type().is_symlink() {
            Ok("unix-symlink")
        } else {
            Err(archive_error(format!("not a link: {}", path.display())))
        }
    }
}

/// Reads a Unix symlink, Windows symlink, or junction. Any other node is refused.
pub(crate) fn read_link_node(path: &Path) -> Result<LinkNode, CaptureError> {
    if !linked_metadata(&fs::symlink_metadata(path)?) {
        return Err(archive_error(format!("not a link: {}", path.display())));
    }
    Ok(LinkNode {
        kind: link_kind(path)?,
        target: fs::read_link(path)?,
    })
}

/// Requires at least one attempt record of the task, and a terminal state on every one. A task
/// without a readable record is unknown.
pub(super) fn task_attempts_terminated(task: &Path) -> Result<(), CaptureError> {
    use dispatch::host_attempt_state::{HostAttemptState, HostTerminalState};

    fn terminal_field(log: &Path) -> Result<Option<String>, CaptureError> {
        check_archive_path(log)?;
        let text = String::from_utf8_lossy(&fs::read(log)?).into_owned();
        let mut lines = text.lines();
        if lines.next() != Some("GAL-DISPATCH-LOG v1") {
            return Ok(None);
        }
        Ok(Some(
            lines
                .take_while(|line| *line != "---STDOUT---")
                .find_map(|line| line.strip_prefix("terminal_state:"))
                .map(|state| state.trim().to_owned())
                .unwrap_or_default(),
        ))
    }
    let unfinished = || {
        archive_error(format!(
            "task has a nonterminated or undeterminable attempt: {}",
            task.display()
        ))
    };
    check_archive_path(task)?;
    let mut attempts = 0;
    for entry in fs::read_dir(task)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "log") {
            if let Some(state) = terminal_field(&path)? {
                if state.is_empty() || state == "started" {
                    return Err(unfinished());
                }
                attempts += 1;
            }
        }
    }
    let hosts = task.join("host-attempts");
    check_archive_path(&hosts)?;
    if hosts.try_exists()? {
        for entry in fs::read_dir(hosts)? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            check_archive_path(&path)?;
            HostAttemptState::decode_immutable(&fs::read(&path)?).map_err(|_| unfinished())?;
            if path.with_extension("close-claim").try_exists()?
                || terminal_field(&path.with_extension("log.md"))?
                    .and_then(|state| HostTerminalState::parse(&state))
                    .is_none()
            {
                return Err(unfinished());
            }
            attempts += 1;
        }
    }
    if attempts == 0 {
        return Err(unfinished());
    }
    Ok(())
}

/// Accepts a link strictly inside one task's `red-proof` directory once every attempt of that
/// task has terminated. The directory itself and its ancestors must be plain directories.
pub(super) fn check_auxiliary_link(scope: &Path, path: &Path) -> Result<(), CaptureError> {
    let parts: Vec<_> = path
        .strip_prefix(scope)
        .map(|relative| relative.components().collect())
        .unwrap_or_default();
    match (parts.as_slice(), path.parent()) {
        ([task, auxiliary, _, ..], Some(parent)) if auxiliary.as_os_str() == "red-proof" => {
            check_archive_path(parent)?;
            task_attempts_terminated(&scope.join(task))
        }
        _ => Err(archive_error(format!(
            "archive path contains a link: {}",
            path.display()
        ))),
    }
}

pub(super) fn archive_error(message: impl Into<String>) -> CaptureError {
    CaptureError(message.into())
}

pub(super) fn archive_json(value: &Value) -> Result<Vec<u8>, CaptureError> {
    serde_json::to_vec(value).map_err(|error| archive_error(error.to_string()))
}

pub(super) fn archive_root(common: &Path) -> PathBuf {
    common.join("gal/archive/v1")
}

pub(super) fn check_archive_path(path: &Path) -> Result<(), CaptureError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, std::path::Component::ParentDir) {
            return Err(archive_error("archive source contains parent traversal"));
        }
        current.push(component);
        if matches!(component, std::path::Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if linked_metadata(&metadata) {
                    return Err(archive_error(format!(
                        "archive path contains a link: {}",
                        current.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(super) fn archive_write(path: &Path, bytes: &[u8]) -> Result<(), CaptureError> {
    use std::io::Write;
    check_archive_path(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| archive_error("archive path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn archive_replace(path: &Path, bytes: &[u8]) -> Result<(), CaptureError> {
    check_archive_path(path)?;
    let temporary = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    archive_write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

/// Boundary a legacy closure marker had. Exactly one verifiable proof may match its root, run, and
/// scope, and that proof must have recorded this exact marker and not be revoked. Missing evidence
/// or any second matching proof leaves the boundary unknown.
pub(super) fn proven_closure_boundary(
    common: &Path,
    marker: &Path,
    bytes: &[u8],
    value: &Value,
) -> Option<String> {
    let root: PathBuf = serde_json::from_value(value["source_worktree"].clone()).ok()?;
    let run = value["run_id"].as_str()?;
    let scope = value["scope"].as_str()?;
    let digest = digest_bytes(bytes);
    let mut found = Vec::new();
    for file in fs::read_dir(archive_root(common).join("proofs")).ok()? {
        let name = file.ok()?.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        let Ok(proof) = read_archive_proof(common, id) else {
            continue;
        };
        if proof.source_worktree == root && proof.run_id == run && proof.scope == scope {
            found.push((id.to_owned(), proof));
        }
    }
    let [(id, proof)] = found.as_slice() else {
        return None;
    };
    let revoked = archive_root(common)
        .join("revoked")
        .join(format!("{id}.json"));
    (proof.closure_markers.get(marker) == Some(&digest) && !revoked.try_exists().ok()?)
        .then(|| proof.boundary.clone())
}

/// Boundary a new marker records. A marker that already closes the whole worktree, including one
/// whose boundary cannot be proven, keeps closing it when the same plan is archived again.
pub(super) fn closure_boundary_to_record(
    common: &Path,
    marker: &Path,
    requested: &str,
) -> Result<String, CaptureError> {
    check_archive_path(marker)?;
    let bytes = match fs::read(marker) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(requested.into()),
        Err(error) => return Err(error.into()),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| archive_error(error.to_string()))?;
    let recorded = match value.get("boundary") {
        Some(boundary) => boundary.as_str().map(str::to_owned),
        None => proven_closure_boundary(common, marker, &bytes, &value),
    };
    Ok(match recorded.as_deref() {
        Some("pipeline-clean") => requested.into(),
        _ => "worktree-remove".into(),
    })
}

/// Classifies every link node under the scope without following any of them. An unsupported node
/// is an error.
pub(crate) fn scope_link_nodes(scope: &Path) -> Result<Vec<(PathBuf, LinkNode)>, String> {
    let mut pending = vec![scope.to_path_buf()];
    let mut links = Vec::new();
    while let Some(directory) = pending.pop() {
        let failed = |error: std::io::Error| format!("{}: {error}", directory.display());
        for entry in std::fs::read_dir(&directory).map_err(failed)? {
            let path = entry.map_err(failed)?.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(failed)?;
            if linked_metadata(&metadata) {
                let node = read_link_node(&path).map_err(|error| error.to_string())?;
                links.push((path, node));
            } else if metadata.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(links)
}
