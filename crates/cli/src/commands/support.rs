//! Code that several command handlers share: how they start `git` and read its output, and
//! how they read the clock.

pub(crate) mod clock;
pub(crate) mod finalize_progress;
pub(crate) mod git;
pub(crate) mod protected_paths;
pub(crate) mod repo_read;
pub(crate) mod test_command;
pub(crate) mod verification_map;
