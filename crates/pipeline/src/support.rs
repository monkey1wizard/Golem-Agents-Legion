//! Foundations that the crates above `pipeline` share: path resolution, the git common
//! directory, the atomic file write, the toolchain identity, the integration branch, how `git` is
//! started and how the clock is read.
//! Nothing here reads a run state or holds a lock, so every caller can use it directly.

pub mod atomic_write;
pub mod clock;
pub mod file_lock;
pub mod git_command;
pub mod git_dir;
pub mod integration_branch;
pub mod receipt_path;
pub mod toolchain;
pub mod worktree_root;
