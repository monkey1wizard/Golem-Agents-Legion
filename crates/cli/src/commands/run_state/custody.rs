//! Who holds a pipeline scope: the directory lock that lets one operation at a time write
//! to a scope, and the reclaim of a custody whose owner process has died.

use std::fs;
use std::path::{Path, PathBuf};

pub(crate) struct OperationCustody {
    _lock: EntryLock,
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_CUSTODY_OWNER_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make the next custody `owner` write on this thread fail. Test only.
#[cfg(test)]
pub(crate) fn fail_next_custody_owner_write() {
    FAIL_NEXT_CUSTODY_OWNER_WRITE.with(|flag| flag.set(true));
}

fn write_custody_owner(path: &Path, owner: &str) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_NEXT_CUSTODY_OWNER_WRITE.with(|flag| flag.replace(false)) {
        return Err(std::io::Error::other(
            "injected custody owner write failure",
        ));
    }
    fs::write(path, owner)
}

impl crate::commands::usage_capture::HoldsCustody for OperationCustody {}

impl OperationCustody {
    fn scope_root(worktree: &Path, scope: &str) -> Result<PathBuf, String> {
        let worktree = fs::canonicalize(worktree).map_err(|e| e.to_string())?;
        let worktree = pipeline::support::worktree_root::resolve_worktree_root(&worktree);
        if scope.is_empty()
            || scope.starts_with('.')
            || !scope
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err("invalid operation custody scope".into());
        }
        Ok(worktree.join(".dev/pipeline").join(scope))
    }

    fn acquire_in_root(root: &Path) -> Result<Self, String> {
        let lock = EntryLock::acquire(root.join(".operation-custody"))
            .map_err(|e| format!("operation custody unavailable: {e}"))?;
        let pid = std::process::id();
        let birth =
            dispatch::dispatch::process_birth_identity(pid).unwrap_or_else(|| "none".to_owned());
        let owner = format!("pid={pid}\nbirth={birth}\n");
        if let Err(err) = write_custody_owner(&lock.0.join("owner"), &owner) {
            drop(lock);
            return Err(format!("operation custody owner write failed: {err}"));
        }
        Ok(Self { _lock: lock })
    }

    pub(crate) fn acquire(worktree: &Path, scope: &str) -> Result<Self, String> {
        let root = Self::scope_root(worktree, scope)?;
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        Self::acquire_in_root(&root)
    }

    /// Inspect and reclaim in one call. Recovery callers that must record the
    /// previous owner before any deletion use `inspect_stale` and
    /// `StaleCustodyReclaim::reclaim` instead.
    #[cfg(test)]
    pub(crate) fn acquire_or_reclaim_stale(
        worktree: &Path,
        scope: &str,
    ) -> Result<(Self, Option<String>), String> {
        let inspection = Self::inspect_stale(worktree, scope)?;
        let previous_owner = inspection.previous_owner().map(str::to_owned);
        let custody = inspection.reclaim()?;
        Ok((custody, previous_owner))
    }

    /// Take the scope's `.operation-custody.lock` and validate any existing
    /// custody without changing it. The returned value keeps the lock held, so
    /// a second reclaimer blocks until it is dropped and then refuses on the
    /// fresh custody. Refuses a custody that is not a regular directory, a
    /// missing, linked, or malformed `owner`, and a live or unknown owner.
    pub(crate) fn inspect_stale(
        worktree: &Path,
        scope: &str,
    ) -> Result<StaleCustodyReclaim, String> {
        use fs2::FileExt;
        let root = Self::scope_root(worktree, scope)?;
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let lock_file_path = root.join(".operation-custody.lock");
        dispatch::dispatch::reject_link_path(&lock_file_path)?;
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_file_path)
            .map_err(|e| format!("operation custody lock unavailable: {e}"))?;
        lock_file
            .lock_exclusive()
            .map_err(|e| format!("operation custody lock failed: {e}"))?;
        let custody_dir = root.join(".operation-custody");
        let previous_owner = match fs::symlink_metadata(&custody_dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("operation custody unavailable: {e}")),
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err("operation custody is not a regular directory".into());
                }
                let owner_path = custody_dir.join("owner");
                dispatch::dispatch::reject_link_path(&owner_path)?;
                let owner_meta = fs::symlink_metadata(&owner_path)
                    .map_err(|_| {
                        format!(
                            "operation custody '{}' has no owner record; it predates owner records, so nothing proves its owner is gone",
                            custody_dir.display()
                        )
                    })?;
                if owner_meta.file_type().is_symlink() || !owner_meta.is_file() {
                    return Err("operation custody owner record is not a regular file".into());
                }
                let owner_text = fs::read_to_string(&owner_path)
                    .map_err(|e| format!("operation custody owner unreadable: {e}"))?;
                let mut pid: Option<u32> = None;
                let mut birth: Option<Option<String>> = None;
                for line in owner_text.lines() {
                    let Some((k, v)) = line.split_once('=') else {
                        return Err("operation custody owner record malformed".into());
                    };
                    match k {
                        "pid" if pid.is_none() => {
                            pid = v.parse::<u32>().ok().filter(|p| *p > 0);
                            if pid.is_none() {
                                return Err("operation custody owner pid malformed".into());
                            }
                        }
                        "birth" if birth.is_none() => {
                            if v.is_empty() {
                                return Err("operation custody owner birth malformed".into());
                            }
                            birth = Some((v != "none").then(|| v.to_owned()));
                        }
                        _ => return Err("operation custody owner record malformed".into()),
                    }
                }
                let (Some(pid), Some(birth)) = (pid, birth) else {
                    return Err("operation custody owner record incomplete".into());
                };
                if dispatch::dispatch::process_ownership(pid, birth.as_deref())
                    != dispatch::dispatch::ProcessOwnership::Dead
                {
                    return Err(format!(
                        "operation custody is held by live or unknown pid {pid}"
                    ));
                }
                Some(owner_text)
            }
        };
        Ok(StaleCustodyReclaim {
            _lock_file: lock_file,
            root,
            previous_owner,
        })
    }
}

/// A validated, not yet executed custody reclaim. Holding it keeps the
/// scope's `.operation-custody.lock` exclusively locked.
pub(crate) struct StaleCustodyReclaim {
    _lock_file: fs::File,
    root: PathBuf,
    previous_owner: Option<String>,
}

impl StaleCustodyReclaim {
    /// The raw `owner` record of the stale custody, or `None` when no custody
    /// existed at inspection.
    pub(crate) fn previous_owner(&self) -> Option<&str> {
        self.previous_owner.as_deref()
    }

    /// Delete the stale custody seen at inspection and acquire a new one. The
    /// `owner` record must still match the inspected bytes.
    pub(crate) fn reclaim(self) -> Result<OperationCustody, String> {
        if let Some(expected) = &self.previous_owner {
            let custody_dir = self.root.join(".operation-custody");
            let owner_path = custody_dir.join("owner");
            dispatch::dispatch::reject_link_path(&owner_path)?;
            let current = fs::read_to_string(&owner_path)
                .map_err(|e| format!("operation custody owner unreadable: {e}"))?;
            if &current != expected {
                return Err("operation custody owner changed since inspection".into());
            }
            fs::remove_file(&owner_path)
                .map_err(|e| format!("failed to remove stale custody owner: {e}"))?;
            fs::remove_dir(&custody_dir)
                .map_err(|e| format!("failed to remove stale custody dir: {e}"))?;
        }
        let custody = OperationCustody::acquire_in_root(&self.root)?;
        drop(self);
        Ok(custody)
    }
}

pub(in crate::commands) struct EntryLock(PathBuf);
impl EntryLock {
    pub(in crate::commands) fn acquire(path: PathBuf) -> std::io::Result<Self> {
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for EntryLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("owner"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_that_could_leave_the_pipeline_directory_is_refused() {
        let repo = tempfile::tempdir().unwrap();
        for scope in ["", ".hidden", "a/b", r"a\b", "a b"] {
            assert!(
                OperationCustody::acquire(repo.path(), scope).is_err(),
                "{scope:?}"
            );
        }
        assert!(!repo.path().join(".dev").exists());
    }

    #[test]
    fn a_held_scope_refuses_a_second_holder_until_the_first_is_dropped() {
        let repo = tempfile::tempdir().unwrap();
        let first = OperationCustody::acquire(repo.path(), "scope").unwrap();
        assert!(OperationCustody::acquire(repo.path(), "scope").is_err());
        drop(first);
        assert!(OperationCustody::acquire(repo.path(), "scope").is_ok());
    }
}
