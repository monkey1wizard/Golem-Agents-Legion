use super::*;

pub struct HostAttemptAbandonHooks {
    pub publish_terminal: std::sync::Arc<dyn Fn(&Path, &[u8]) -> Result<(), String> + Send + Sync>,
    pub restore: std::sync::Arc<dyn Fn(&Path, &[u8]) -> Result<(), String> + Send + Sync>,
    pub validate_after_restore: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub before_cleanup: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub after_first_cleanup: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub boundary: std::sync::Arc<dyn Fn(HostAttemptAbandonBoundary) + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAttemptAbandonBoundary {
    ClaimCreated,
    OrphanLeasesAcquired,
    Restore,
    Restored,
    Publication,
    Published,
    Cleanup,
    PartialCleanup,
}

impl Default for HostAttemptAbandonHooks {
    fn default() -> Self {
        Self {
            publish_terminal: std::sync::Arc::new(|path, bytes| atomic_host_write(path, bytes)),
            restore: std::sync::Arc::new(|path, bytes| atomic_host_write(path, bytes)),
            validate_after_restore: std::sync::Arc::new(|| Ok(())),
            before_cleanup: std::sync::Arc::new(|| Ok(())),
            after_first_cleanup: std::sync::Arc::new(|| Ok(())),
            boundary: std::sync::Arc::new(|_| {}),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HostAttemptAbandonError {
    #[error("host attempt manifest could not be loaded")]
    Manifest,
    #[error("host attempt identity does not match")]
    Identity,
    #[error("host attempt custody mutex is held or unavailable")]
    Mutex,
    #[error("host attempt claim is invalid or unavailable")]
    Claim,
    #[error("a later or unfinished host attempt exists for this task")]
    LaterOrUnfinishedAttempt,
    #[error("host attempt prompt does not match original snapshot")]
    PromptMismatch,
    #[error("host attempt receipt already exists")]
    ExistingReceipt,
    #[error("coordinator-owned host attempts cannot be abandoned")]
    CoordinatorOwned,
    #[error("host attempt log is missing or malformed")]
    Log,
    #[error("host attempt lease ownership validation failed")]
    Lease,
    #[error("host attempt artifact ownership does not match recorded digests")]
    Ownership,
    #[error("host attempt snapshot or spec validation failed")]
    Snapshot,
    #[error("host attempt snapshot restoration failed")]
    Restore,
    #[error("host attempt validation failed after a possible prompt write")]
    Validation,
    #[error("host attempt abandoned publication failed")]
    Publish,
    #[error("host attempt cleanup failed")]
    Cleanup,
}

/// Digest of prompt bytes for the contract comparison, or `None` when the bytes are not text.
pub type PromptContractDigest = fn(&[u8]) -> Option<String>;

/// Injectable close boundary operations. Defaults use the production atomic
/// publisher and allow the real lease cleanup to run.
pub struct HostAttemptCloseHooks {
    pub publish_terminal: fn(&Path, &[u8]) -> Result<(), String>,
    pub before_cleanup: fn() -> Result<(), String>,
    pub boundary: std::sync::Arc<dyn Fn(HostAttemptCloseBoundary) + Send + Sync>,
    pub publish_no_writeback: bool,
    /// Digest of the prompt text for the contract comparison. The dispatch crate cannot read
    /// plan sections, so the caller supplies it. An attempt that stores a contract digest
    /// refuses to close without it.
    pub prompt_contract_digest: Option<PromptContractDigest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAttemptCloseBoundary {
    Placement,
    Publication,
    PreCleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAttemptPlacementOutcome {
    RejectedBeforeWrite,
    MayHaveWritten,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAttemptPlacementFailure {
    pub cause: String,
    pub outcome: HostAttemptPlacementOutcome,
}

impl From<String> for HostAttemptPlacementFailure {
    fn from(cause: String) -> Self {
        Self {
            cause,
            outcome: HostAttemptPlacementOutcome::MayHaveWritten,
        }
    }
}

impl From<&str> for HostAttemptPlacementFailure {
    fn from(cause: &str) -> Self {
        cause.to_owned().into()
    }
}

impl Default for HostAttemptCloseHooks {
    fn default() -> Self {
        Self {
            publish_terminal: |path, bytes| atomic_host_write(path, bytes),
            before_cleanup: || Ok(()),
            boundary: std::sync::Arc::new(|_| {}),
            publish_no_writeback: false,
            prompt_contract_digest: None,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HostAttemptCloseError {
    #[error("host attempt manifest could not be loaded")]
    Manifest,
    #[error("host attempt identity does not match")]
    Identity,
    #[error("host attempt close claim failed")]
    Claim,
    #[error("host attempt custody mutex is held or unavailable")]
    Mutex,
    #[error("host attempt lease validation failed")]
    Lease,
    #[error("host attempt log is not started")]
    Log,
    #[error("host session verification failed")]
    Session,
    #[error("host session has no model evidence")]
    ModelEvidenceMissing,
    #[error("host session model or effort does not match the selected tier")]
    ModelTierMismatch,
    #[error("host attempt prompt digest changed")]
    Prompt,
    #[error("host attempt has no worktree changes")]
    NoWriteback,
    #[error("test or audit changed the assigned workdir")]
    WorkdirChanged,
    #[error("host attempt receipt is missing or empty")]
    Receipt,
    #[error("receipt placement failed: {}", .0.cause)]
    Placement(HostAttemptPlacementFailure),
    #[error("host attempt terminal log publication failed")]
    Publish,
    #[error("receipt was placed but terminal evidence was not published")]
    PlacedNotPublished,
    #[error("host attempt lease cleanup failed")]
    Cleanup,
}

pub(crate) fn worktree_change_set(
    worktree: &Path,
    prompt: Option<&Path>,
) -> Option<std::collections::BTreeSet<String>> {
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(worktree)
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let prompt_relative = prompt
        .and_then(|path| path.strip_prefix(worktree).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    Some(
        String::from_utf8_lossy(&status.stdout)
            .lines()
            .filter_map(|line| {
                let path = line.get(3..)?.trim_matches('"').replace('\\', "/");
                (!path.starts_with(".dev/pipeline/")
                    && prompt_relative.as_deref() != Some(path.as_str()))
                .then_some(path)
            })
            .collect(),
    )
}

/// Full commit id of `HEAD` in `worktree`, or `None` when git cannot resolve it.
pub(super) fn host_worktree_head(worktree: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .current_dir(worktree)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let head = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!head.is_empty()).then_some(head)
}

pub(super) fn host_worktree_fingerprint(
    worktree: &Path,
    prompt: &Path,
) -> Option<(String, String)> {
    let prompt_relative = prompt
        .strip_prefix(worktree)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(worktree)
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let filtered: Vec<u8> = String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|line| {
            let path = line
                .get(3..)
                .unwrap_or("")
                .trim_matches('"')
                .replace('\\', "/");
            !path.starts_with(".dev/pipeline/") && path != prompt_relative
        })
        .flat_map(|line| [line.as_bytes(), b"\n"].concat())
        .collect();
    let diff = std::process::Command::new("git")
        .args(["diff", "HEAD", "--", ".", ":(exclude).dev/pipeline/**"])
        .arg(format!(":(exclude){prompt_relative}"))
        .current_dir(worktree)
        .output()
        .ok()?;
    if !diff.status.success() {
        return None;
    }
    Some((
        format!("{:x}", sha2::Sha256::digest(filtered)),
        format!("{:x}", sha2::Sha256::digest(diff.stdout)),
    ))
}

pub(super) fn atomic_host_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("invalid host evidence path")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temporary = parent.join(format!(
        ".host-attempt-{}-{}.tmp",
        std::process::id(),
        REMOTE_RECEIPT_LEASE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(&temporary, path).map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        e.to_string()
    })
}
