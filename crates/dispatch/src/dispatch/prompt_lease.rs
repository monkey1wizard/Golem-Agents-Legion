use super::*;

pub struct PromptWriterLease {
    pub(super) lock_path: PathBuf,
    owner_token: String,
    retained: bool,
    released: bool,
}

pub(crate) struct OrdinaryHostLeaseSnapshot {
    receipt: Option<(PathBuf, Vec<u8>)>,
    prompt: (PathBuf, Vec<u8>),
}

pub(crate) fn validate_ordinary_host_leases(
    workdir: &Path,
    prompt: &Path,
    receipt: &Path,
    owner_token: &str,
) -> Result<OrdinaryHostLeaseSnapshot, DispatchError> {
    let workdir = workdir
        .canonicalize()
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let prompt = absolute_lexical(prompt)
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?
        .canonicalize()
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let receipt = absolute_lexical(receipt)
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let expected_owner = sanitize_header_value(owner_token);
    let prompt_lock = workdir
        .join(LEASE_ROOT)
        .join("prompt-writers")
        .join(format!("{:016x}.lock", receipt_lock_hash(&prompt)));
    reject_link_components_absolute(&prompt_lock)?;
    let prompt_bytes = std::fs::read(&prompt_lock).map_err(|error| {
        DispatchError::ReceiptPrepare(format!("cannot read prompt lease: {error}"))
    })?;
    let prompt_text =
        std::str::from_utf8(&prompt_bytes).map_err(|_| DispatchError::LeaseOwnerMismatch)?;
    let prompt_record = exact_lease_record(
        prompt_text,
        &[
            "owner_token",
            "prompt",
            "workdir",
            "receipt",
            "dispatcher_pid",
            "start_identity",
        ],
    )?;
    let recorded_receipt = prompt_record
        .get("receipt")
        .ok_or(DispatchError::LeaseOwnerMismatch)?;
    if prompt_record.get("owner_token") != Some(&expected_owner)
        || !recovery_path_matches(prompt_record.get("prompt").map(String::as_str), &prompt)
        || !recovery_path_matches(prompt_record.get("workdir").map(String::as_str), &workdir)
        || !recovery_path_matches(Some(recorded_receipt), &receipt)
        || prompt_record
            .get("dispatcher_pid")
            .and_then(|pid| pid.parse::<u32>().ok())
            != owner_token
                .strip_prefix("host_")
                .and_then(|value| value.split_once('_'))
                .and_then(|(pid, _)| pid.parse::<u32>().ok())
        || !prompt_record
            .get("start_identity")
            .and_then(|identity| identity.split_once(':'))
            .is_some_and(|(pid, timestamp)| {
                !timestamp.is_empty()
                    && pid.parse::<u32>().ok()
                        == owner_token
                            .strip_prefix("host_")
                            .and_then(|value| value.split_once('_'))
                            .and_then(|(pid, _)| pid.parse::<u32>().ok())
            })
    {
        return Err(DispatchError::LeaseOwnerMismatch);
    }
    let recorded_receipt = absolute_lexical(Path::new(recorded_receipt))
        .map_err(|error| DispatchError::ReceiptPrepare(error.to_string()))?;
    let receipt_lock = workdir.join(LEASE_ROOT).join(format!(
        "{:016x}.lock",
        receipt_lock_hash(&recorded_receipt)
    ));
    reject_link_components_absolute(&receipt_lock)?;
    let receipt_snapshot = match std::fs::read(&receipt_lock) {
        Ok(bytes) => {
            let text =
                std::str::from_utf8(&bytes).map_err(|_| DispatchError::LeaseOwnerMismatch)?;
            let record = exact_lease_record(text, &["receipt", "owner_token"])?;
            if !recovery_path_matches(record.get("receipt").map(String::as_str), &receipt)
                || record.get("owner_token") != Some(&expected_owner)
            {
                return Err(DispatchError::LeaseOwnerMismatch);
            }
            Some((receipt_lock, bytes))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(DispatchError::ReceiptPrepare(error.to_string())),
    };
    Ok(OrdinaryHostLeaseSnapshot {
        receipt: receipt_snapshot,
        prompt: (prompt_lock, prompt_bytes),
    })
}

pub(crate) fn release_ordinary_host_leases(
    snapshot: OrdinaryHostLeaseSnapshot,
) -> Result<(), DispatchError> {
    if let Some((path, bytes)) = snapshot.receipt {
        reject_link_components_absolute(&path)?;
        if std::fs::read(&path).map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))?
            != bytes
        {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        std::fs::remove_file(&path)
            .map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))?;
    }
    let (path, bytes) = snapshot.prompt;
    reject_link_components_absolute(&path)?;
    if std::fs::read(&path).map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))?
        != bytes
    {
        return Err(DispatchError::LeaseOwnerMismatch);
    }
    std::fs::remove_file(&path).map_err(|error| DispatchError::ReceiptCleanup(error.to_string()))
}

pub(crate) fn exact_lease_record<'a>(
    text: &'a str,
    expected_keys: &[&str],
) -> Result<std::collections::BTreeMap<&'a str, String>, DispatchError> {
    let mut record = std::collections::BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or(DispatchError::LeaseOwnerMismatch)?;
        if !expected_keys.contains(&key) || record.insert(key, value.to_owned()).is_some() {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
    }
    if record.len() != expected_keys.len() {
        return Err(DispatchError::LeaseOwnerMismatch);
    }
    Ok(record)
}

pub(crate) fn recovery_path_matches(actual: Option<&str>, expected: &Path) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    let actual = normalize_lexical(Path::new(actual));
    #[cfg(windows)]
    {
        let strip_extended = |path: &Path| {
            let rendered = path.to_string_lossy();
            let rendered = rendered.strip_prefix(r"\\?\").unwrap_or(&rendered);
            rendered.replace('/', "\\")
        };
        // An 8.3 short name and its long form name the same directory, so
        // compare the resolved existing prefixes when the spellings differ.
        strip_extended(&actual) == strip_extended(expected)
            || strip_extended(&resolve_existing_prefix(&actual))
                == strip_extended(&resolve_existing_prefix(expected))
    }
    #[cfg(not(windows))]
    {
        actual == expected
    }
}

/// Canonicalizes the longest existing ancestor of `path` and appends the rest.
/// Returns `path` unchanged when no ancestor resolves.
#[cfg(windows)]
pub(super) fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(resolved) = cursor.canonicalize() {
            return tail
                .iter()
                .rev()
                .fold(resolved, |base, part| base.join(part));
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                cursor = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}
impl PromptWriterLease {
    pub fn reattach(
        workdir: &Path,
        prompt: &Path,
        owner_token: &str,
    ) -> Result<Self, DispatchError> {
        let wd = workdir
            .canonicalize()
            .map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
        let prompt = absolute_lexical(prompt)
            .map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?
            .canonicalize()
            .map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
        let path = wd
            .join(LEASE_ROOT)
            .join("prompt-writers")
            .join(format!("{:016x}.lock", receipt_lock_hash(&prompt)));
        let expected = sanitize_header_value(owner_token);
        let body = std::fs::read_to_string(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DispatchError::LeaseMissing
            } else {
                DispatchError::ReceiptPrepare(e.to_string())
            }
        })?;
        let expected_line = format!("owner_token={expected}");
        if body.lines().next() != Some(expected_line.as_str()) {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        Ok(Self {
            lock_path: path,
            owner_token: expected,
            retained: false,
            released: false,
        })
    }
}
impl PromptWriterLease {
    pub fn release_confirmed(&mut self) -> Result<(), DispatchError> {
        if self.retained || self.released {
            return Ok(());
        }
        reject_link_components_absolute(&self.lock_path)?;
        let body = std::fs::read_to_string(&self.lock_path).map_err(|e| {
            DispatchError::ReceiptCleanup(format!("'{}': {e}", self.lock_path.display()))
        })?;
        if body.lines().next() != Some(format!("owner_token={}", self.owner_token).as_str()) {
            return Err(DispatchError::ReceiptCleanup(format!(
                "prompt lease ownership changed for '{}'",
                self.lock_path.display()
            )));
        }
        std::fs::remove_file(&self.lock_path).map_err(|e| {
            DispatchError::ReceiptCleanup(format!("'{}': {e}", self.lock_path.display()))
        })?;
        self.released = true;
        Ok(())
    }
    pub fn retain(&mut self) {
        self.retained = true;
    }
}

pub fn acquire_prompt_writer_lease(
    workdir: &Path,
    prompt: &Path,
    receipt: Option<&Path>,
    owner_token: &str,
) -> Result<PromptWriterLease, DispatchError> {
    let canonical_workdir = workdir
        .canonicalize()
        .map_err(|e| DispatchError::ReceiptPrepare(format!("cannot canonicalize workdir: {e}")))?;
    let prompt_absolute =
        absolute_lexical(prompt).map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
    reject_link_components_absolute(&prompt_absolute)?;
    let canonical_prompt = prompt_absolute
        .canonicalize()
        .map_err(|e| DispatchError::ReceiptPrepare(format!("cannot canonicalize prompt: {e}")))?;
    let root = canonical_workdir.join(LEASE_ROOT).join("prompt-writers");
    std::fs::create_dir_all(&root).map_err(|e| {
        DispatchError::ReceiptPrepare(format!("cannot create prompt lease root: {e}"))
    })?;
    reject_link_components_absolute(&root)?;
    let hash = receipt_lock_hash(&canonical_prompt);
    let lock_path = root.join(format!("{hash:016x}.lock"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| {
            DispatchError::ReceiptPrepare(format!(
                "prompt writer lease conflict '{}': {e}",
                lock_path.display()
            ))
        })?;
    let identity = format!("{}:{}", std::process::id(), utc_now_iso8601());
    let owner_token = sanitize_header_value(owner_token);
    let body = format!(
        "owner_token={owner_token}\nprompt={}\nworkdir={}\nreceipt={}\ndispatcher_pid={}\nstart_identity={}\n",
        canonical_prompt.display(),
        canonical_workdir.display(),
        receipt.map(|p| p.display().to_string()).unwrap_or_default(),
        std::process::id(),
        identity
    );
    if let Err(e) = file.write_all(body.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(&lock_path);
        return Err(DispatchError::ReceiptPrepare(format!(
            "cannot initialize prompt lease: {e}"
        )));
    }
    Ok(PromptWriterLease {
        lock_path,
        owner_token,
        retained: false,
        released: false,
    })
}

impl PromptWriterLease {
    pub(crate) fn acquire_or_reattach_same_owner(
        workdir: &Path,
        prompt: &Path,
        receipt: Option<&Path>,
        owner_token: &str,
    ) -> Result<(Self, bool), DispatchError> {
        let canonical_workdir = workdir.canonicalize().map_err(|e| {
            DispatchError::ReceiptPrepare(format!("cannot canonicalize workdir: {e}"))
        })?;
        let prompt_absolute =
            absolute_lexical(prompt).map_err(|e| DispatchError::ReceiptPrepare(e.to_string()))?;
        reject_link_components_absolute(&prompt_absolute)?;
        let canonical_prompt = prompt_absolute.canonicalize().map_err(|e| {
            DispatchError::ReceiptPrepare(format!("cannot canonicalize prompt: {e}"))
        })?;
        let lease_root = canonical_workdir.join(LEASE_ROOT);
        reject_link_components_absolute(&lease_root)?;
        let root = lease_root.join("prompt-writers");
        std::fs::create_dir_all(&root).map_err(|e| {
            DispatchError::ReceiptPrepare(format!("cannot create prompt lease root: {e}"))
        })?;
        reject_link_components_absolute(&root)?;
        let hash = receipt_lock_hash(&canonical_prompt);
        let lock_path = root.join(format!("{hash:016x}.lock"));
        reject_link_components_absolute(&lock_path)?;
        let owner_token = sanitize_header_value(owner_token);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let identity = format!("{}:{}", std::process::id(), utc_now_iso8601());
                let body = format!(
                    "owner_token={owner_token}\nprompt={}\nworkdir={}\nreceipt={}\ndispatcher_pid={}\nstart_identity={}\n",
                    canonical_prompt.display(),
                    canonical_workdir.display(),
                    receipt.map(|p| p.display().to_string()).unwrap_or_default(),
                    std::process::id(),
                    identity
                );
                if let Err(e) = file.write_all(body.as_bytes()) {
                    drop(file);
                    let _ = std::fs::remove_file(&lock_path);
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "cannot initialize prompt lease: {e}"
                    )));
                }
                Ok((
                    Self {
                        lock_path,
                        owner_token,
                        retained: false,
                        released: false,
                    },
                    true,
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                reject_link_components_absolute(&lock_path)?;
                let metadata = std::fs::symlink_metadata(&lock_path)
                    .map_err(|_| DispatchError::LeaseOwnerMismatch)?;
                if metadata_is_link_like(&metadata) || !metadata.is_file() {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                let body = std::fs::read_to_string(&lock_path).map_err(|read_err| {
                    if read_err.kind() == std::io::ErrorKind::NotFound {
                        DispatchError::LeaseMissing
                    } else {
                        DispatchError::ReceiptPrepare(read_err.to_string())
                    }
                })?;
                if body.lines().next() != Some(format!("owner_token={owner_token}").as_str()) {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                let record = exact_lease_record(
                    &body,
                    &[
                        "owner_token",
                        "prompt",
                        "workdir",
                        "receipt",
                        "dispatcher_pid",
                        "start_identity",
                    ],
                )?;
                let resolve_against_workdir = |raw: &Path| {
                    if raw.is_absolute() {
                        normalize_lexical(raw)
                    } else {
                        normalize_lexical(&canonical_workdir.join(raw))
                    }
                };
                let receipt_matches = match (receipt, record.get("receipt").map(String::as_str)) {
                    (Some(expected), Some(recorded)) if !recorded.is_empty() => {
                        recovery_path_matches(
                            Some(&resolve_against_workdir(Path::new(recorded)).to_string_lossy()),
                            &resolve_against_workdir(expected),
                        )
                    }
                    (None, Some(recorded)) => recorded.is_empty(),
                    _ => false,
                };
                if record.get("owner_token") != Some(&owner_token)
                    || !recovery_path_matches(
                        record.get("prompt").map(String::as_str),
                        &canonical_prompt,
                    )
                    || !recovery_path_matches(
                        record.get("workdir").map(String::as_str),
                        &canonical_workdir,
                    )
                    || !receipt_matches
                    || record
                        .get("dispatcher_pid")
                        .and_then(|pid| pid.parse::<u32>().ok())
                        .is_none_or(|pid| pid == 0)
                    || record
                        .get("start_identity")
                        .is_none_or(|identity| identity.is_empty())
                {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                Ok((
                    Self {
                        lock_path,
                        owner_token,
                        retained: false,
                        released: false,
                    },
                    false,
                ))
            }
            Err(e) => Err(DispatchError::ReceiptPrepare(format!(
                "prompt writer lease conflict '{}': {e}",
                lock_path.display()
            ))),
        }
    }
}
