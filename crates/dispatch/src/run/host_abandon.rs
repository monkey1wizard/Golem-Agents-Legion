use super::*;

/// Abandon a host attempt after its owner has confirmed that its writer stopped.
/// Existing claims are recoverable only while this process owns the stable mutex.
pub fn abandon_host_attempt(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    hooks: &HostAttemptAbandonHooks,
) -> Result<(), HostAttemptAbandonError> {
    abandon_host_attempt_with_recovery(
        worktree,
        task_scope_dir,
        task_scope,
        attempt_id,
        expected_task,
        phase,
        host,
        None,
        hooks,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn abandon_host_attempt_with_recovery(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    orphan_request: Option<&OrdinaryHostAbandonRequest>,
    hooks: &HostAttemptAbandonHooks,
) -> Result<(), HostAttemptAbandonError> {
    use crate::host_attempt_state::{HostAttemptState, HostTerminalState};

    if let Some(request) = orphan_request {
        validate_ordinary_host_request_paths(request)?;
    }

    let expected_scope = worktree.join(".dev/pipeline");
    if !task_scope_dir.starts_with(&expected_scope)
        || task_scope_dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(HostAttemptAbandonError::Manifest);
    }
    let manifest_path = HostAttemptState::manifest_path_for(task_scope_dir, attempt_id)
        .map_err(|_| HostAttemptAbandonError::Manifest)?;
    if orphan_request.is_some() {
        reject_recovery_links(&manifest_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        match std::fs::symlink_metadata(&manifest_path) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {}
            _ => return Err(HostAttemptAbandonError::Manifest),
        }
    }
    let state = HostAttemptState::load(&manifest_path, attempt_id)
        .map_err(|_| HostAttemptAbandonError::Manifest)?;
    state
        .matches_identity(worktree, expected_task, phase, host)
        .map_err(|_| HostAttemptAbandonError::Identity)?;
    if state.task != task_scope {
        return Err(HostAttemptAbandonError::Identity);
    }
    let orphan_receipt = if let Some(request) = orphan_request {
        if state.mode != "host-subagent" {
            return Err(HostAttemptAbandonError::Identity);
        }
        reject_recovery_links(&state.prompt).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if state
            .prompt
            .canonicalize()
            .map_err(|_| HostAttemptAbandonError::Identity)?
            != request
                .prompt
                .canonicalize()
                .map_err(|_| HostAttemptAbandonError::Identity)?
        {
            return Err(HostAttemptAbandonError::Identity);
        }
        let Some(recorded_receipt) = state.receipt_path.as_deref() else {
            return Err(HostAttemptAbandonError::Identity);
        };
        let resolved_receipt = resolve_under_worktree(&state.worktree, recorded_receipt);
        reject_recovery_links(&resolved_receipt).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if normalize_recovery_path(&resolved_receipt) != normalize_recovery_path(&request.receipt) {
            return Err(HostAttemptAbandonError::Identity);
        }
        if state.profile == "codex_stop_v1" {
            return Err(HostAttemptAbandonError::CoordinatorOwned);
        }
        ensure_coordinator_absent(task_scope_dir)?;
        let custody_path = HostAttemptState::custody_lock_path_for(task_scope_dir, attempt_id)
            .map_err(|_| HostAttemptAbandonError::Manifest)?;
        reject_recovery_links(&custody_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        Some(resolved_receipt)
    } else {
        if state.profile == "codex_stop_v1" {
            return Err(HostAttemptAbandonError::CoordinatorOwned);
        }
        None
    };

    let _custody = state
        .acquire_custody_lock_at(task_scope_dir)
        .map_err(|_| HostAttemptAbandonError::Mutex)?;
    let claim = manifest_path.with_extension("close-claim");
    let claim_was_present = if orphan_request.is_some() {
        reject_recovery_links(&claim).map_err(|_| HostAttemptAbandonError::Claim)?;
        match std::fs::symlink_metadata(&claim) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&claim).map_err(|_| HostAttemptAbandonError::Claim)?;
                false
            }
            _ => return Err(HostAttemptAbandonError::Claim),
        }
    } else {
        match std::fs::symlink_metadata(&claim) {
            Ok(metadata) => {
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(HostAttemptAbandonError::Claim);
                }
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&claim).map_err(|_| HostAttemptAbandonError::Claim)?;
                false
            }
            Err(_) => return Err(HostAttemptAbandonError::Claim),
        }
    };
    (hooks.boundary)(HostAttemptAbandonBoundary::ClaimCreated);

    let mut may_have_written = false;
    let mut receipt_lease: Option<crate::dispatch::PreparedReceipt> = None;
    let mut prompt_lease: Option<crate::dispatch::PromptWriterLease> = None;
    let mut orphan_rollback: Option<(bool, bool, String)> = None;
    let result = (|| {
        let (terminal, cleanup_terminal) = if let (Some(request), Some(state_receipt)) =
            (orphan_request, orphan_receipt.as_deref())
        {
            verify_orphan_preconditions(
                request,
                &state,
                task_scope_dir,
                &manifest_path,
                &claim,
                state_receipt,
            )?;
            let acquired = crate::dispatch::acquire_orphan_host_leases_same_owner(
                &state.worktree,
                &state.prompt,
                state_receipt,
                &state.attempt_id,
            )
            .map_err(|_| HostAttemptAbandonError::Lease)?;
            orphan_rollback = Some((
                acquired.prompt_created,
                acquired.receipt_created,
                acquired.owner_token,
            ));
            receipt_lease = Some(acquired.receipt);
            prompt_lease = Some(acquired.prompt);
            (hooks.boundary)(HostAttemptAbandonBoundary::OrphanLeasesAcquired);
            verify_orphan_preconditions(
                request,
                &state,
                task_scope_dir,
                &manifest_path,
                &claim,
                state_receipt,
            )?;
            (None, false)
        } else {
            let terminal = read_host_terminal(&state.log_path)?;
            let cleanup_terminal = matches!(
                terminal,
                Some(HostTerminalState::Completed | HostTerminalState::Abandoned)
            );

            receipt_lease = attach_receipt_lease(worktree, &state)?;
            prompt_lease = attach_prompt_lease(worktree, &state)?;
            validate_cleanup_artifacts(&state)?;

            if !cleanup_terminal && (receipt_lease.is_none() || prompt_lease.is_none()) {
                return Err(HostAttemptAbandonError::Lease);
            }
            (terminal, cleanup_terminal)
        };

        if phase == "test" {
            let scope = red_proof_scope(&state.prompt).ok_or(HostAttemptAbandonError::Cleanup)?;
            remove_red_proof_worktrees(worktree, scope, expected_task).map_err(|error| {
                eprintln!("red-proof cleanup failed: {error}");
                HostAttemptAbandonError::Cleanup
            })?;
        }

        if !cleanup_terminal {
            validate_snapshot(&state)?;
            validate_spec(&state)?;
            // From this point an I/O error can follow a partial prompt replacement.
            may_have_written = true;
            (hooks.boundary)(HostAttemptAbandonBoundary::Restore);
            let snapshot = std::fs::read(&state.snapshot_path)
                .map_err(|_| HostAttemptAbandonError::Snapshot)?;
            (hooks.restore)(&state.prompt, &snapshot)
                .map_err(|_| HostAttemptAbandonError::Restore)?;
            (hooks.validate_after_restore)().map_err(|_| HostAttemptAbandonError::Validation)?;
            (hooks.boundary)(HostAttemptAbandonBoundary::Restored);
            (hooks.boundary)(HostAttemptAbandonBoundary::Publication);
            let prior = terminal.map_or("started", HostTerminalState::as_str);
            let log = crate::dispatch::host_attempt_log_header(&state, "abandoned", None).replacen(
                "terminal_state:  abandoned",
                &format!("terminal_state:  abandoned\nprior_terminal_state: {prior}"),
                1,
            );
            (hooks.publish_terminal)(&state.log_path, log.as_bytes())
                .map_err(|_| HostAttemptAbandonError::Publish)?;
            (hooks.boundary)(HostAttemptAbandonBoundary::Published);
        }

        (hooks.boundary)(HostAttemptAbandonBoundary::Cleanup);
        (hooks.before_cleanup)().map_err(|_| HostAttemptAbandonError::Cleanup)?;
        // Cleanup may partially remove owned artifacts before returning an error.
        may_have_written = true;
        if let Some(lease) = receipt_lease.as_mut() {
            lease
                .release_reattached_checked()
                .map_err(|_| HostAttemptAbandonError::Cleanup)?;
            (hooks.boundary)(HostAttemptAbandonBoundary::PartialCleanup);
            (hooks.after_first_cleanup)().map_err(|_| HostAttemptAbandonError::Cleanup)?;
        }
        if let Some(lease) = prompt_lease.as_mut() {
            lease
                .release_confirmed()
                .map_err(|_| HostAttemptAbandonError::Cleanup)?;
        }
        remove_if_present(&state.snapshot_path)?;
        remove_if_present(&state.spec_path)?;
        std::fs::remove_dir(&claim).map_err(|_| HostAttemptAbandonError::Cleanup)?;
        Ok(())
    })();

    if result.is_err() && !may_have_written {
        if let Some((prompt_created, receipt_created, owner_token)) = orphan_rollback {
            if receipt_created {
                if let Some(lease) = receipt_lease.as_mut() {
                    let _ = lease.release_owned_checked(&owner_token);
                }
            }
            if prompt_created {
                if let Some(lease) = prompt_lease.as_mut() {
                    let _ = lease.release_confirmed();
                }
            }
        }
        if !claim_was_present {
            let _ = std::fs::remove_dir(&claim);
        }
    }
    result
}

pub struct OrdinaryHostAbandonRequest {
    worktree: PathBuf,
    raw_worktree: PathBuf,
    task_scope_dir: PathBuf,
    raw_prompt: PathBuf,
    prompt: PathBuf,
    task_scope: String,
    attempt_id: String,
    expected_task: String,
    phase: String,
    host: String,
    receipt: PathBuf,
    recover_missing_leases: bool,
}

impl OrdinaryHostAbandonRequest {
    #[allow(
        clippy::too_many_arguments,
        reason = "Keep raw paths, resolved paths, and attempt identity explicit at the recovery call site."
    )]
    pub fn new(
        worktree: &Path,
        raw_worktree: &Path,
        task_scope_dir: &Path,
        raw_prompt: &Path,
        prompt: &Path,
        task_scope: &str,
        attempt_id: &str,
        expected_task: &str,
        phase: &str,
        host: &str,
        receipt: &Path,
    ) -> Self {
        Self {
            worktree: worktree.to_path_buf(),
            raw_worktree: raw_worktree.to_path_buf(),
            task_scope_dir: task_scope_dir.to_path_buf(),
            raw_prompt: raw_prompt.to_path_buf(),
            prompt: prompt.to_path_buf(),
            task_scope: task_scope.to_owned(),
            attempt_id: attempt_id.to_owned(),
            expected_task: expected_task.to_owned(),
            phase: phase.to_owned(),
            host: host.to_owned(),
            receipt: receipt.to_path_buf(),
            recover_missing_leases: false,
        }
    }

    pub fn with_missing_lease_recovery(mut self) -> Self {
        self.recover_missing_leases = true;
        self
    }
}

pub fn abandon_ordinary_host_attempt(
    request: &OrdinaryHostAbandonRequest,
    hooks: &HostAttemptAbandonHooks,
) -> Result<(), HostAttemptAbandonError> {
    use crate::host_attempt_state::HostAttemptState;

    let expected_scope = request.worktree.join(".dev/pipeline");
    if !request.task_scope_dir.starts_with(&expected_scope)
        || request
            .task_scope_dir
            .file_name()
            .and_then(|value| value.to_str())
            != Some(request.task_scope.as_str())
        || request
            .task_scope_dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(HostAttemptAbandonError::Manifest);
    }
    let manifest =
        HostAttemptState::manifest_path_for(&request.task_scope_dir, &request.attempt_id)
            .map_err(|_| HostAttemptAbandonError::Manifest)?;
    match std::fs::symlink_metadata(&manifest) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(HostAttemptAbandonError::Manifest);
            }
            return abandon_host_attempt_with_recovery(
                &request.worktree,
                &request.task_scope_dir,
                &request.task_scope,
                &request.attempt_id,
                &request.expected_task,
                &request.phase,
                &request.host,
                request.recover_missing_leases.then_some(request),
                hooks,
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if request.recover_missing_leases {
                return Err(HostAttemptAbandonError::Manifest);
            }
        }
        Err(_) => return Err(HostAttemptAbandonError::Manifest),
    }
    validate_ordinary_host_request_paths(request)?;
    if !legacy_host_attempt_id(&request.attempt_id) {
        return Err(HostAttemptAbandonError::Identity);
    }
    let deterministic_receipt = request.task_scope_dir.join(format!(
        "{}-{}.receipt.md",
        request.expected_task, request.phase
    ));
    if normalize_recovery_path(&request.receipt) != normalize_recovery_path(&deterministic_receipt)
    {
        return Err(HostAttemptAbandonError::Identity);
    }
    let custody_path =
        HostAttemptState::custody_lock_path_for(&request.task_scope_dir, &request.attempt_id)
            .map_err(|_| HostAttemptAbandonError::Manifest)?;
    reject_recovery_links(&custody_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    let _custody =
        HostAttemptState::acquire_custody_lock_for(&request.task_scope_dir, &request.attempt_id)
            .map_err(|_| HostAttemptAbandonError::Mutex)?;
    for path in [
        &manifest,
        &manifest.with_extension("close-claim"),
        &request
            .task_scope_dir
            .join("host-attempts")
            .join(format!("{}.log.md", request.attempt_id)),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join("coordinator.json"),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join(".coordinator-revision-lock"),
        &request.receipt,
    ] {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::Claim),
        }
    }
    let leases = crate::dispatch::validate_ordinary_host_leases(
        &request.worktree,
        &request.prompt,
        &request.receipt,
        &request.attempt_id,
    )
    .map_err(|_| HostAttemptAbandonError::Lease)?;
    match std::fs::symlink_metadata(&manifest) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(HostAttemptAbandonError::Manifest),
    }
    for path in [
        &manifest,
        &manifest.with_extension("close-claim"),
        &request
            .task_scope_dir
            .join("host-attempts")
            .join(format!("{}.log.md", request.attempt_id)),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join("coordinator.json"),
        &request
            .task_scope_dir
            .parent()
            .ok_or(HostAttemptAbandonError::Manifest)?
            .join(".coordinator-revision-lock"),
        &request.receipt,
    ] {
        reject_recovery_links(path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::Claim),
        }
    }
    crate::dispatch::release_ordinary_host_leases(leases)
        .map_err(|_| HostAttemptAbandonError::Cleanup)
}

pub(super) fn legacy_host_attempt_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("host_") else {
        return false;
    };
    let Some((pid, nanos)) = rest.split_once('_') else {
        return false;
    };
    !pid.is_empty()
        && !nanos.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && nanos.bytes().all(|byte| byte.is_ascii_digit())
        && pid.parse::<u32>().is_ok_and(|value| value > 0)
        && nanos.parse::<u128>().is_ok_and(|value| value > 0)
}

pub(super) fn normalize_recovery_path(path: &Path) -> PathBuf {
    let path = crate::dispatch::normalize_lexical(path);
    #[cfg(windows)]
    if let Some(rendered) = path.to_str().and_then(|value| value.strip_prefix(r"\\?\")) {
        return PathBuf::from(rendered);
    }
    path
}

pub(super) fn reject_recovery_links(path: &Path) -> std::io::Result<()> {
    if path.is_absolute() {
        return reject_recovery_link_ancestors(path, None);
    }
    if path.has_root()
        || matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        )
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "recovery path must be absolute or relative to the current directory",
        ));
    }
    let cwd = std::env::current_dir()?;
    reject_recovery_link_ancestors(&cwd, None)?;
    reject_recovery_link_ancestors(path, Some(&cwd))
}

pub(super) fn reject_recovery_link_ancestors(
    path: &Path,
    cwd: Option<&Path>,
) -> std::io::Result<()> {
    // A trailing separator can make symlink_metadata follow a directory link.
    let mut components: Vec<_> = path
        .components()
        .as_path()
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .collect();
    components.reverse();
    for component in components {
        // Join each ancestor separately so an ensuing `..` cannot hide a link.
        let absolute_component;
        let component = if let Some(cwd) = cwd {
            absolute_component = cwd.join(component);
            &absolute_component
        } else {
            component
        };
        match std::fs::symlink_metadata(component) {
            Ok(metadata) => {
                #[cfg(windows)]
                let link = {
                    use std::os::windows::fs::MetadataExt;
                    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let link = metadata.file_type().is_symlink();
                if link {
                    return Err(std::io::Error::other("link-like path component"));
                }
            }
            // Windows can resolve `..` after a missing component.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn validate_ordinary_host_request_paths(
    request: &OrdinaryHostAbandonRequest,
) -> Result<(), HostAttemptAbandonError> {
    for path in [
        &request.raw_worktree,
        &request.worktree,
        &request.task_scope_dir,
        &request.raw_prompt,
        &request.prompt,
        &request.receipt,
    ] {
        reject_recovery_links(path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    }
    let canonical_worktree = request
        .raw_worktree
        .canonicalize()
        .map_err(|_| HostAttemptAbandonError::Identity)?;
    let canonical_prompt = request
        .raw_prompt
        .canonicalize()
        .map_err(|_| HostAttemptAbandonError::Identity)?;
    if canonical_worktree
        != request
            .worktree
            .canonicalize()
            .map_err(|_| HostAttemptAbandonError::Identity)?
        || canonical_prompt
            != request
                .prompt
                .canonicalize()
                .map_err(|_| HostAttemptAbandonError::Identity)?
        || request.task_scope != request.expected_task
    {
        return Err(HostAttemptAbandonError::Identity);
    }
    Ok(())
}

pub(super) fn resolve_under_worktree(worktree: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        worktree.join(path)
    }
}

pub(super) fn ensure_coordinator_absent(
    task_scope_dir: &Path,
) -> Result<(), HostAttemptAbandonError> {
    let plan_scope_dir = task_scope_dir
        .parent()
        .ok_or(HostAttemptAbandonError::Manifest)?;
    for name in ["coordinator.json", ".coordinator-revision-lock"] {
        let path = plan_scope_dir.join(name);
        reject_recovery_links(&path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::CoordinatorOwned),
        }
    }
    Ok(())
}

pub(super) fn parse_attempt_timestamp_millis(value: &str) -> Option<u128> {
    let secs = crate::host_session::epoch_seconds(value).ok()? as u128;
    if value.len() == 24 && value.as_bytes()[19] == b'.' && value.as_bytes()[23] == b'Z' {
        let millis: u128 = value[20..23].parse().ok()?;
        Some(secs * 1000 + millis)
    } else {
        Some(secs * 1000)
    }
}

pub(super) fn parse_complete_host_log_header(
    log_path: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<String, HostAttemptAbandonError> {
    reject_recovery_links(log_path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    let log = std::fs::read_to_string(log_path).map_err(|_| HostAttemptAbandonError::Log)?;
    let mut lines = log.lines();
    if lines.next() != Some("GAL-DISPATCH-LOG v1") {
        return Err(HostAttemptAbandonError::Log);
    }
    let mut header = std::collections::BTreeMap::new();
    let mut header_ended = false;
    for line in lines {
        if line == "---STDOUT---" {
            header_ended = true;
            break;
        }
        let (key, value) = line.split_once(':').ok_or(HostAttemptAbandonError::Log)?;
        if header.insert(key, value.trim()).is_some() {
            return Err(HostAttemptAbandonError::Log);
        }
    }
    if !header_ended {
        return Err(HostAttemptAbandonError::Log);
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
            return Err(HostAttemptAbandonError::Log);
        }
    }
    header
        .get("terminal_state")
        .copied()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or(HostAttemptAbandonError::Log)
}

pub(super) fn verify_same_task_attempts_clear(
    task_scope_dir: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    use crate::host_attempt_state::{HostAttemptState, HostTerminalState};

    let attempts_dir = task_scope_dir.join("host-attempts");
    reject_recovery_links(&attempts_dir).map_err(|_| HostAttemptAbandonError::Manifest)?;
    let self_started_ms = parse_attempt_timestamp_millis(&state.started_at)
        .ok_or(HostAttemptAbandonError::Manifest)?;
    let entries =
        std::fs::read_dir(&attempts_dir).map_err(|_| HostAttemptAbandonError::Manifest)?;
    for entry in entries {
        let entry = entry.map_err(|_| HostAttemptAbandonError::Manifest)?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        reject_recovery_links(&path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(HostAttemptAbandonError::Manifest);
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            return Err(HostAttemptAbandonError::Manifest);
        };
        if stem == state.attempt_id {
            continue;
        }
        let other =
            HostAttemptState::load(&path, stem).map_err(|_| HostAttemptAbandonError::Manifest)?;
        if other.worktree != state.worktree || other.task != state.task {
            return Err(HostAttemptAbandonError::Manifest);
        }
        let other_started_ms = parse_attempt_timestamp_millis(&other.started_at)
            .ok_or(HostAttemptAbandonError::Manifest)?;
        if other_started_ms > self_started_ms {
            return Err(HostAttemptAbandonError::LaterOrUnfinishedAttempt);
        }
        let other_log = resolve_under_worktree(&other.worktree, &other.log_path);
        let Ok(other_terminal) = parse_complete_host_log_header(&other_log, &other) else {
            return Err(HostAttemptAbandonError::LaterOrUnfinishedAttempt);
        };
        if !matches!(
            HostTerminalState::parse(&other_terminal),
            Some(HostTerminalState::Completed | HostTerminalState::Abandoned)
        ) {
            return Err(HostAttemptAbandonError::LaterOrUnfinishedAttempt);
        }
    }
    Ok(())
}

pub(super) fn verify_orphan_preconditions(
    request: &OrdinaryHostAbandonRequest,
    state: &crate::host_attempt_state::HostAttemptState,
    task_scope_dir: &Path,
    manifest_path: &Path,
    claim: &Path,
    state_receipt: &Path,
) -> Result<(), HostAttemptAbandonError> {
    validate_ordinary_host_request_paths(request)?;
    ensure_coordinator_absent(task_scope_dir)?;
    let custody_path = crate::host_attempt_state::HostAttemptState::custody_lock_path_for(
        task_scope_dir,
        &state.attempt_id,
    )
    .map_err(|_| HostAttemptAbandonError::Manifest)?;
    let lease_root = state.worktree.join(LEASE_ROOT);
    let prompt_writers_dir = lease_root.join("prompt-writers");
    for path in [
        &state.worktree,
        &state.prompt,
        &state.snapshot_path,
        &state.spec_path,
        &state.log_path,
        state_receipt,
        manifest_path,
        &custody_path,
        claim,
        &lease_root,
        &prompt_writers_dir,
    ] {
        reject_recovery_links(path).map_err(|_| HostAttemptAbandonError::Manifest)?;
    }

    let terminal = parse_complete_host_log_header(&state.log_path, state)?;
    if terminal != "started" {
        return Err(HostAttemptAbandonError::Log);
    }

    verify_same_task_attempts_clear(task_scope_dir, state)?;

    validate_snapshot(state)?;
    validate_spec(state)?;

    for receipt_path in [state_receipt, request.receipt.as_path()] {
        match std::fs::symlink_metadata(receipt_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(HostAttemptAbandonError::ExistingReceipt),
        }
    }

    let prompt_bytes =
        std::fs::read(&state.prompt).map_err(|_| HostAttemptAbandonError::PromptMismatch)?;
    let snapshot_bytes =
        std::fs::read(&state.snapshot_path).map_err(|_| HostAttemptAbandonError::Snapshot)?;
    if prompt_bytes != snapshot_bytes {
        return Err(HostAttemptAbandonError::PromptMismatch);
    }

    Ok(())
}

pub(super) fn read_host_terminal(
    path: &Path,
) -> Result<Option<crate::host_attempt_state::HostTerminalState>, HostAttemptAbandonError> {
    let log = std::fs::read_to_string(path).map_err(|_| HostAttemptAbandonError::Log)?;
    for line in log.lines() {
        if let Some(value) = line.strip_prefix("terminal_state:  ") {
            if value == "started" {
                return Ok(None);
            }
            return crate::host_attempt_state::HostTerminalState::parse(value)
                .map(Some)
                .ok_or(HostAttemptAbandonError::Log);
        }
    }
    Err(HostAttemptAbandonError::Log)
}

pub(super) fn attach_receipt_lease(
    worktree: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<Option<crate::dispatch::PreparedReceipt>, HostAttemptAbandonError> {
    let Some(path) = state.receipt_path.as_deref() else {
        return Ok(None);
    };
    match crate::dispatch::PreparedReceipt::reattach(worktree, path, &state.attempt_id) {
        Ok(lease) => Ok(Some(lease)),
        Err(crate::dispatch::DispatchError::LeaseMissing) => Ok(None),
        Err(_) => Err(HostAttemptAbandonError::Lease),
    }
}

pub(super) fn attach_prompt_lease(
    worktree: &Path,
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<Option<crate::dispatch::PromptWriterLease>, HostAttemptAbandonError> {
    match crate::dispatch::PromptWriterLease::reattach(worktree, &state.prompt, &state.attempt_id) {
        Ok(lease) => Ok(Some(lease)),
        Err(crate::dispatch::DispatchError::LeaseMissing) => Ok(None),
        Err(_) => Err(HostAttemptAbandonError::Lease),
    }
}

pub(super) fn validate_snapshot(
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    let bytes =
        std::fs::read(&state.snapshot_path).map_err(|_| HostAttemptAbandonError::Snapshot)?;
    let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
    if state.snapshot_sha256.as_deref() != Some(digest.as_str())
        || state.prompt_sha256.as_deref() != Some(digest.as_str())
    {
        return Err(HostAttemptAbandonError::Snapshot);
    }
    Ok(())
}

pub(super) fn validate_spec(
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    let bytes = std::fs::read(&state.spec_path).map_err(|_| HostAttemptAbandonError::Snapshot)?;
    if format!("{:x}", sha2::Sha256::digest(&bytes)) != state.spec_sha256 {
        return Err(HostAttemptAbandonError::Snapshot);
    }
    Ok(())
}

pub(super) fn validate_cleanup_artifacts(
    state: &crate::host_attempt_state::HostAttemptState,
) -> Result<(), HostAttemptAbandonError> {
    for (path, expected) in [
        (&state.snapshot_path, state.snapshot_sha256.as_deref()),
        (&state.spec_path, Some(state.spec_sha256.as_str())),
    ] {
        match std::fs::read(path) {
            Ok(bytes) => {
                let digest = format!("{:x}", sha2::Sha256::digest(bytes));
                if expected != Some(digest.as_str()) {
                    return Err(HostAttemptAbandonError::Ownership);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(HostAttemptAbandonError::Snapshot),
        }
    }
    Ok(())
}

pub(super) fn remove_if_present(path: &Path) -> Result<(), HostAttemptAbandonError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(HostAttemptAbandonError::Cleanup),
    }
}
