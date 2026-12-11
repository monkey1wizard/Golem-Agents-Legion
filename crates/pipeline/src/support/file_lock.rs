//! Bounded waits for the file locks that every worktree of one repository shares.

use fs2::FileExt;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long a waiter stays silent before it names the lock that it waits for.
const LOCK_NOTICE_AFTER: Duration = Duration::from_secs(2);
/// The interval between two notices of one waiter.
const LOCK_NOTICE_EVERY: Duration = Duration::from_secs(10);
/// The longest wait for a lock whose holders keep it only for short record writes.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(60);

/// The result of one bounded wait for an exclusive file lock.
pub enum LockWait {
    Held(fs::File),
    /// The lock stayed busy. The text names the lock file and the seconds waited.
    TimedOut(String),
}

/// Waits for the exclusive lock on `path` for at most `timeout`. A waiter never blocks without
/// a bound, because the lock is shared by every worktree of the repository. `notice` receives a
/// line after two seconds and then every ten seconds, so a waiting command is never silent.
pub fn wait_for_file_lock(
    path: &Path,
    timeout: Duration,
    mut notice: impl FnMut(&str),
) -> std::io::Result<LockWait> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let started = Instant::now();
    let mut next_notice = LOCK_NOTICE_AFTER;
    loop {
        if file.try_lock_exclusive().is_ok() {
            return Ok(LockWait::Held(file));
        }
        let waited = started.elapsed();
        if waited >= timeout {
            return Ok(LockWait::TimedOut(format!(
                "{} is still locked by another gal command after {} s",
                path.display(),
                waited.as_secs()
            )));
        }
        if waited >= next_notice {
            notice(&format!(
                "gal: waiting for the lock {} held by another gal command; waited {} s",
                path.display(),
                waited.as_secs()
            ));
            next_notice = waited + LOCK_NOTICE_EVERY;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
