use super::*;

/// Verify that the receipt file exists and is non-empty.
///
/// Returns `true` only when the file exists and has at least one byte. An empty
/// file or a missing file both count as "no receipt".
pub fn verify_receipt(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

/// Resolve and establish the pre-spawn freshness precondition for a receipt.
///
/// A pre-existing `*.receipt.md` file inside `<workdir>/.dev/pipeline/` and
/// outside `<workdir>/.dev/pipeline/.locks/` is dispatcher-managed and may be
/// removed before the child starts. Every other pre-existing path is rejected
/// without deletion.
pub(super) fn prepare_receipt_with_owner(
    cfg: &SpawnConfig,
    owner: &str,
) -> Result<Option<PreparedReceipt>, DispatchError> {
    let Some(configured) = cfg.receipt_path.as_deref() else {
        return Ok(None);
    };

    prepare_receipt_path_with_owner(&cfg.workdir, configured, owner).map(Some)
}

/// A workdir-resolved receipt protected by an atomic dispatcher-owned lease.
/// Dropping the guard releases the lease; process crashes intentionally leave a
/// stale lease behind so a later attempt fails closed pending operator cleanup.
pub(crate) struct PreparedReceipt {
    pub(super) path: PathBuf,
    pub(super) lock_path: PathBuf,
    pub(super) release_on_drop: bool,
}

impl PreparedReceipt {
    #[allow(dead_code)]
    pub(crate) fn reattach(
        workdir: &Path,
        configured: &Path,
        owner_token: &str,
    ) -> Result<Self, DispatchError> {
        let wd = absolute_lexical(workdir)?;
        let path = if configured.is_absolute() {
            normalize_lexical(configured)
        } else {
            normalize_lexical(&wd.join(configured))
        };
        let lock = normalize_lexical(
            &wd.join(LEASE_ROOT)
                .join(format!("{:016x}.lock", receipt_lock_hash(&path))),
        );
        let body = std::fs::read_to_string(&lock).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DispatchError::LeaseMissing
            } else {
                DispatchError::ReceiptPrepare(e.to_string())
            }
        })?;
        let expected = format!("owner_token={}", sanitize_header_value(owner_token));
        if body.lines().nth(1) != Some(expected.as_str()) {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        Ok(Self {
            path,
            lock_path: lock,
            release_on_drop: false,
        })
    }
}

impl PreparedReceipt {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn verify(&self) -> bool {
        reject_link_components_absolute(&self.path).is_ok()
            && std::fs::metadata(&self.path)
                .map(|metadata| metadata.is_file() && metadata.len() > 0)
                .unwrap_or(false)
    }

    /// Atomically materialize fetched receipt bytes without overwriting a path
    /// that appeared after preparation. Component checks before and after
    /// parent creation reject link/reparse mediation on the control node.
    pub(crate) fn write_fetched(&self, bytes: &[u8]) -> Result<(), DispatchError> {
        if bytes.is_empty() {
            return Err(DispatchError::ReceiptPrepare(
                "refusing to materialize an empty fetched receipt".to_string(),
            ));
        }
        reject_link_components_absolute(&self.path)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                DispatchError::ReceiptPrepare(format!(
                    "failed to create fetched receipt parent '{}': {error}",
                    parent.display()
                ))
            })?;
        }
        reject_link_components_absolute(&self.path)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)
            .map_err(|error| {
                DispatchError::ReceiptPrepare(format!(
                    "failed to atomically create fetched receipt '{}': {error}",
                    self.path.display()
                ))
            })?;
        file.write_all(bytes).map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to write fetched receipt '{}': {error}",
                self.path.display()
            ))
        })?;
        if self.verify() {
            Ok(())
        } else {
            Err(DispatchError::ReceiptPrepare(format!(
                "fetched receipt '{}' failed post-write verification",
                self.path.display()
            )))
        }
    }

    /// Preserve the lease after this guard drops. Used only when process-tree
    /// termination could not be confirmed: releasing would let a later attempt
    /// reuse the path while the old child may still be writing to it.
    pub(crate) fn retain_lease(&mut self) {
        self.release_on_drop = false;
    }

    pub(crate) fn release_checked(&mut self) -> Result<(), DispatchError> {
        if !self.release_on_drop {
            return Ok(());
        }
        self.release_on_drop = false;
        std::fs::remove_file(&self.lock_path).map_err(|error| {
            DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
        })
    }

    pub(crate) fn release_reattached_checked(&mut self) -> Result<(), DispatchError> {
        self.release_on_drop = true;
        self.release_checked()
    }

    pub(crate) fn release_owned_checked(&mut self, owner_token: &str) -> Result<(), DispatchError> {
        self.release_on_drop = false;
        reject_link_components_absolute(&self.lock_path)?;
        let metadata = std::fs::symlink_metadata(&self.lock_path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                DispatchError::LeaseMissing
            } else {
                DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
            }
        })?;
        if metadata_is_link_like(&metadata) || !metadata.is_file() {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        let body = std::fs::read_to_string(&self.lock_path).map_err(|error| {
            DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
        })?;
        let record = exact_lease_record(&body, &["receipt", "owner_token"])?;
        let expected_owner = sanitize_header_value(owner_token);
        if record.get("owner_token") != Some(&expected_owner)
            || !recovery_path_matches(record.get("receipt").map(String::as_str), &self.path)
        {
            return Err(DispatchError::LeaseOwnerMismatch);
        }
        std::fs::remove_file(&self.lock_path).map_err(|error| {
            DispatchError::ReceiptCleanup(format!("'{}': {error}", self.lock_path.display()))
        })
    }

    pub(crate) fn acquire_or_reattach_same_owner(
        configured_workdir: &Path,
        configured: &Path,
        owner_token: &str,
    ) -> Result<(Self, bool), DispatchError> {
        let workdir = absolute_lexical(configured_workdir)?;
        let receipt = if configured.is_absolute() {
            normalize_lexical(configured)
        } else {
            normalize_lexical(&workdir.join(configured))
        };
        let managed_root = normalize_lexical(&workdir.join(PIPELINE_ROOT));
        let lock_root = normalize_lexical(&workdir.join(LEASE_ROOT));

        reject_link_components_absolute(&managed_root)?;
        std::fs::create_dir_all(&lock_root).map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to create receipt lease directory '{}': {error}",
                lock_root.display()
            ))
        })?;
        reject_link_components_absolute(&lock_root)?;
        if receipt.starts_with(&lock_root) {
            return Err(DispatchError::ReceiptPrepare(format!(
                "receipt '{}' targets reserved dispatcher lease directory '{}'",
                receipt.display(),
                lock_root.display()
            )));
        }
        let lock_path = lock_root.join(format!("{:016x}.lock", receipt_lock_hash(&receipt)));
        reject_link_components_absolute(&lock_path)?;
        let expected_owner = sanitize_header_value(owner_token);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut lock_file) => {
                if let Err(error) = writeln!(
                    lock_file,
                    "receipt={}\nowner_token={}",
                    receipt.display(),
                    expected_owner
                ) {
                    drop(lock_file);
                    let _ = std::fs::remove_file(&lock_path);
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "failed to initialize receipt lease '{}': {error}",
                        lock_path.display()
                    )));
                }
                Ok((
                    Self {
                        path: receipt,
                        lock_path,
                        release_on_drop: false,
                    },
                    true,
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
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
                let record = exact_lease_record(&body, &["receipt", "owner_token"])?;
                if record.get("owner_token") != Some(&expected_owner)
                    || !recovery_path_matches(record.get("receipt").map(String::as_str), &receipt)
                {
                    return Err(DispatchError::LeaseOwnerMismatch);
                }
                Ok((
                    Self {
                        path: receipt,
                        lock_path,
                        release_on_drop: false,
                    },
                    false,
                ))
            }
            Err(error) => Err(DispatchError::ReceiptPrepare(format!(
                "failed to acquire receipt lease '{}' for '{}': {error}",
                lock_path.display(),
                receipt.display()
            ))),
        }
    }
}

pub(crate) struct AcquiredOrphanLeases {
    pub(crate) prompt: PromptWriterLease,
    pub(crate) prompt_created: bool,
    pub(crate) receipt: PreparedReceipt,
    pub(crate) receipt_created: bool,
    pub(crate) owner_token: String,
}

pub(crate) fn acquire_orphan_host_leases_same_owner(
    workdir: &Path,
    prompt: &Path,
    receipt: &Path,
    owner_token: &str,
) -> Result<AcquiredOrphanLeases, DispatchError> {
    let (mut prompt_lease, prompt_created) = PromptWriterLease::acquire_or_reattach_same_owner(
        workdir,
        prompt,
        Some(receipt),
        owner_token,
    )?;
    let (receipt_lease, receipt_created) =
        match PreparedReceipt::acquire_or_reattach_same_owner(workdir, receipt, owner_token) {
            Ok(pair) => pair,
            Err(error) => {
                if prompt_created {
                    let _ = prompt_lease.release_confirmed();
                }
                return Err(error);
            }
        };
    Ok(AcquiredOrphanLeases {
        prompt: prompt_lease,
        prompt_created,
        receipt: receipt_lease,
        receipt_created,
        owner_token: sanitize_header_value(owner_token),
    })
}

pub(crate) fn receipt_snapshot_limit() -> Result<u64, DispatchError> {
    let Some(home) = dirs::home_dir() else {
        return Err(DispatchError::ReceiptPrepare(
            "receipt snapshot configuration is unreadable".into(),
        ));
    };
    let path = home.join(".gal/config/config.json");
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DEFAULT_RECEIPT_SNAPSHOT_MAX_BYTES);
        }
        Err(_) => {
            return Err(DispatchError::ReceiptPrepare(
                "receipt snapshot configuration is unreadable".into(),
            ));
        }
    };
    parse_receipt_snapshot_limit(file)
}

pub(super) fn parse_receipt_snapshot_limit(file: std::fs::File) -> Result<u64, DispatchError> {
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            DispatchError::ReceiptPrepare("receipt snapshot configuration is unreadable".into())
        })?;
    if bytes.len() as u64 > MAX_RECEIPT_CONFIG_BYTES {
        return Err(DispatchError::ReceiptPrepare(
            "receipt snapshot configuration is invalid".into(),
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
        DispatchError::ReceiptPrepare("receipt snapshot configuration is invalid".into())
    })?;
    parse_receipt_snapshot_limit_value(&value)
}

pub(super) fn parse_receipt_snapshot_limit_value(
    value: &serde_json::Value,
) -> Result<u64, DispatchError> {
    let Some(limit) = value.get("receiptSnapshotMaxBytes") else {
        return Ok(DEFAULT_RECEIPT_SNAPSHOT_MAX_BYTES);
    };
    let Some(limit) = limit
        .as_u64()
        .filter(|n| *n > 0 && *n <= MAX_RECEIPT_SNAPSHOT_MAX_BYTES)
    else {
        return Err(DispatchError::ReceiptPrepare(
            "receipt snapshot configuration is invalid".into(),
        ));
    };
    Ok(limit)
}

pub(super) fn reject_oversized_existing_receipt(
    prepared: &PreparedReceipt,
    limit: u64,
) -> Result<(), DispatchError> {
    match std::fs::metadata(&prepared.path) {
        Ok(metadata) if metadata.is_file() && metadata.len() > limit => Err(
            DispatchError::ReceiptPrepare("receipt exceeds configured snapshot limit".into()),
        ),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DispatchError::ReceiptPrepare(
            "receipt cannot be inspected".into(),
        )),
    }
}

pub(super) fn validated_receipt_snapshot(
    prepared: &PreparedReceipt,
    limit: u64,
) -> Result<Option<ReceiptSnapshot>, DispatchError> {
    reject_link_components_absolute(&prepared.path)?;
    let file = match std::fs::File::open(&prepared.path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(DispatchError::ReceiptPrepare(
                "receipt cannot be read".into(),
            ));
        }
    };
    let metadata = file
        .metadata()
        .map_err(|_| DispatchError::ReceiptPrepare("receipt cannot be inspected".into()))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(DispatchError::ReceiptPrepare(
            "receipt exceeds configured snapshot limit or is empty".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DispatchError::ReceiptPrepare("receipt cannot be read".into()))?;
    let after = std::fs::metadata(&prepared.path)
        .map_err(|_| DispatchError::ReceiptPrepare("receipt cannot be inspected".into()))?;
    if bytes.is_empty() || bytes.len() as u64 > limit || after.len() != metadata.len() {
        return Err(DispatchError::ReceiptPrepare(
            "receipt changed during bounded snapshot".into(),
        ));
    }
    Ok(Some(ReceiptSnapshot {
        path: prepared.path.clone(),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        bytes,
    }))
}

impl Drop for PreparedReceipt {
    fn drop(&mut self) {
        if self.release_on_drop {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

pub(super) fn retain_receipt_lease(prepared_receipt: &mut Option<PreparedReceipt>) {
    if let Some(prepared) = prepared_receipt.as_mut() {
        prepared.retain_lease();
    }
}

pub(super) fn release_receipt_into_result(
    prepared_receipt: &mut Option<PreparedReceipt>,
    result: &mut DispatchResult,
) -> Option<String> {
    let error = prepared_receipt
        .as_mut()
        .and_then(|prepared| prepared.release_checked().err())?;
    result.terminal_state = TerminalState::DisconnectedPartial;
    if !result.stderr.is_empty() {
        result.stderr.push('\n');
    }
    let evidence = format!("{RECEIPT_LEASE_CLEANUP_MARKER}: {error}");
    result.stderr.push_str(&evidence);
    Some(evidence)
}

pub(super) fn write_log_with_cleanup_provenance(
    path: &Path,
    cfg: &SpawnConfig,
    timing: LogTiming<'_>,
    result: &DispatchResult,
    cleanup_error: Option<&str>,
) -> Result<(), DispatchError> {
    match write_log_with_attempt(path, cfg, timing, result) {
        Ok(()) => Ok(()),
        Err(log_error) => match cleanup_error {
            Some(cleanup_error) => Err(DispatchError::ReceiptCleanup(format!(
                "{cleanup_error}; terminal log write also failed: {log_error}"
            ))),
            None => Err(log_error),
        },
    }
}

#[derive(Clone, Copy)]
pub(super) struct LogTiming<'a> {
    pub(super) start_ts: &'a str,
    pub(super) end_ts: &'a str,
    pub(super) duration_ms: u64,
    pub(super) attempt_token: &'a str,
}

/// Resolve and prepare one receipt path for local execution or remote fetch.
/// The lease is always stored under the managed receipts root, including for an
/// external explicit destination, so preparation never mutates external paths.
pub(crate) fn prepare_receipt_path(
    configured_workdir: &Path,
    configured: &Path,
) -> Result<PreparedReceipt, DispatchError> {
    prepare_receipt_path_with_owner(configured_workdir, configured, "legacy")
}

pub(crate) fn prepare_receipt_path_with_owner(
    configured_workdir: &Path,
    configured: &Path,
    owner_token: &str,
) -> Result<PreparedReceipt, DispatchError> {
    let workdir = absolute_lexical(configured_workdir)?;
    let receipt = if configured.is_absolute() {
        normalize_lexical(configured)
    } else {
        normalize_lexical(&workdir.join(configured))
    };
    let managed_root = normalize_lexical(&workdir.join(PIPELINE_ROOT));
    let lock_root = normalize_lexical(&workdir.join(LEASE_ROOT));

    reject_link_components_absolute(&managed_root)?;
    std::fs::create_dir_all(&lock_root).map_err(|error| {
        DispatchError::ReceiptPrepare(format!(
            "failed to create receipt lease directory '{}': {error}",
            lock_root.display()
        ))
    })?;
    reject_link_components_absolute(&lock_root)?;

    if receipt.starts_with(&lock_root) {
        return Err(DispatchError::ReceiptPrepare(format!(
            "receipt '{}' targets reserved dispatcher lease directory '{}'",
            receipt.display(),
            lock_root.display()
        )));
    }

    let lock_path = lock_root.join(format!("{:016x}.lock", receipt_lock_hash(&receipt)));
    let mut lock_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to acquire receipt lease '{}' for '{}': {error}",
                lock_path.display(),
                receipt.display()
            ))
        })?;
    if let Err(error) = writeln!(
        lock_file,
        "receipt={}\nowner_token={}",
        receipt.display(),
        sanitize_header_value(owner_token)
    ) {
        drop(lock_file);
        let primary_error = DispatchError::ReceiptPrepare(format!(
            "failed to initialize receipt lease '{}': {error}",
            lock_path.display()
        ));
        return match std::fs::remove_file(&lock_path) {
            Ok(()) => Err(primary_error),
            Err(cleanup_error) => Err(DispatchError::ReceiptPrepareCleanup(format!(
                "failed to release partially initialized lease '{}': {cleanup_error}; primary preparation failure: {primary_error}",
                lock_path.display()
            ))),
        };
    }
    drop(lock_file);

    let mut prepared = PreparedReceipt {
        path: receipt.clone(),
        lock_path,
        release_on_drop: true,
    };

    let prepare_result = (|| -> Result<(), DispatchError> {
        let managed_receipt = receipt.starts_with(&managed_root)
            && !receipt.starts_with(&lock_root)
            && receipt
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".receipt.md"));
        if managed_receipt {
            reject_link_components_absolute(&receipt)?;
            match receipt.try_exists() {
                Ok(true) => std::fs::remove_file(&receipt).map_err(|error| {
                    DispatchError::ReceiptPrepare(format!(
                        "failed to invalidate managed receipt '{}': {error}",
                        receipt.display()
                    ))
                })?,
                Ok(false) => {}
                Err(error) => {
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "failed to inspect managed receipt '{}': {error}",
                        receipt.display()
                    )));
                }
            }
        } else {
            reject_link_components_absolute(&receipt)?;
            match receipt.try_exists() {
                Ok(true) => {
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "explicit receipt '{}' already exists outside managed root '{}'; refusing to delete or reuse it",
                        receipt.display(),
                        managed_root.display()
                    )));
                }
                Ok(false) => {}
                Err(error) => {
                    return Err(DispatchError::ReceiptPrepare(format!(
                        "failed to inspect explicit receipt '{}': {error}",
                        receipt.display()
                    )));
                }
            }
        }
        Ok(())
    })();
    if let Err(primary_error) = prepare_result {
        return match prepared.release_checked() {
            Ok(()) => Err(primary_error),
            Err(cleanup_error) => Err(DispatchError::ReceiptPrepareCleanup(format!(
                "{cleanup_error}; primary preparation failure: {primary_error}"
            ))),
        };
    }

    Ok(prepared)
}

pub(crate) fn receipt_lock_hash(path: &Path) -> u64 {
    let rendered = path.to_string_lossy();
    #[cfg(windows)]
    let rendered = rendered.to_ascii_lowercase();
    #[cfg(not(windows))]
    let rendered = rendered.into_owned();

    rendered
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
}

pub(crate) fn absolute_lexical(path: &Path) -> Result<PathBuf, DispatchError> {
    if path.is_absolute() {
        return Ok(normalize_lexical(path));
    }
    std::env::current_dir()
        .map(|cwd| normalize_lexical(&cwd.join(path)))
        .map_err(|error| {
            DispatchError::ReceiptPrepare(format!(
                "failed to resolve workdir '{}': {error}",
                path.display()
            ))
        })
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir | Component::Normal(_) => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

pub fn reject_link_path(path: &Path) -> Result<(), String> {
    reject_link_components_absolute(path).map_err(|error| error.to_string())
}

pub(crate) fn reject_link_components_absolute(path: &Path) -> Result<(), DispatchError> {
    let mut ancestors: Vec<_> = path.ancestors().collect();
    ancestors.reverse();
    for cursor in ancestors {
        match std::fs::symlink_metadata(cursor) {
            Ok(metadata) if metadata_is_link_like(&metadata) => {
                return Err(DispatchError::ReceiptPrepare(format!(
                    "receipt path contains a symlink or reparse point '{}'; refusing freshness mutation",
                    cursor.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(DispatchError::ReceiptPrepare(format!(
                    "failed to inspect receipt component '{}': {error}",
                    cursor.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn metadata_is_link_like(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
pub(super) fn metadata_is_link_like(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}
