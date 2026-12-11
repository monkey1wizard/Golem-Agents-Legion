//! Subprocess spawn + stdin feed + process-tree timeout + durable executor log.
//!
//! # Terminal state vocabulary
//!
//! | State                | Meaning                                              |
//! |----------------------|------------------------------------------------------|
//! | `completed`          | Exit 0 (write-back verification)      |
//! | `no-receipt`         | Exit 0 but write-back not confirmed   |
//! | `workdir-escape`     | Not produced by the production dispatch path, retained for historical log vocabulary and match exhaustiveness |
//! | `timeout`            | Process killed because `timeout_secs` elapsed        |
//! | `disconnected-partial` | Non-zero exit code                                 |
//! | `unavailable`        | Executor CLI not found in PATH                       |
//!
//! # Log file format
//!
//! `<log_dir>/<epoch_secs>-<subsec_nanos>-<attempt_seq>-<task_id>-<phase>-<executor>.log`
//!
//! The `<subsec_nanos>-<attempt_seq>` pair makes the path collision-safe. Within
//! one process the `attempt_seq` monotonic counter alone guarantees distinct paths,
//! even for two attempts in the same nanosecond. Across two concurrent `gal`
//! processes the counter does not help (each starts at 0), so `subsec_nanos` is
//! what separates them there — a same-nanosecond cross-process collision is
//! astronomically unlikely but not impossible, which is acceptable because
//! concurrent plans are isolated by worktree and rarely share a log directory.
//!
//! # Marker-before-spawn
//!
//! Before any availability check or process spawn, [`spawn_executor`] allocates the
//! unique attempt path above and durably writes a `terminal_state: started` marker
//! there. Marker-write failure prevents spawn (propagated as [`DispatchError`]).
//! On terminal completion the SAME path is rewritten with the full log content; if
//! that terminal rewrite fails, the file is left holding the `started` marker — this
//! residue is intentional evidence of an unterminated attempt, not a bug.
//!
//! Header lines (always present before stdout/stderr sections):
//! ```text
//! GAL-DISPATCH-LOG v1
//! timestamp_start: <ISO-8601>
//! timestamp_end:   <ISO-8601>
//! duration_ms:     <u64>
//! executor:        <name>
//! phase:           <implement|test|audit|verify>
//! task_id:         <T-NN>
//! git_branch:      <branch>
//! git_head:        <sha7>
//! exit_code:       <i32 or "none">
//! actual_model:    <model-id>
//! workdir_dirty_at_dispatch: <JSON path array | truncated | unavailable> (implement only)
//! terminal_state:  <state>
//! session_id:      <uuid or "none">
//! ---STDOUT---
//! ...
//! ---STDERR---
//! ...
//! ```

use sha2::{Digest, Sha256};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use thiserror::Error;

use crate::executors::{self, NativeUsage, UsageCapability};
use crate::quota::QuotaObservation;
use crate::usage::{ModelRecord, TokenUsage, UsageObservation};

mod attempt_log;
mod cargo_slot;
mod executor;
mod host_process;
mod model;
mod prompt_lease;
mod readiness;
mod receipt;
mod regression_process;
mod result_usage;
mod spawn;

pub use attempt_log::*;
pub use cargo_slot::*;
pub use executor::*;
pub use host_process::*;
pub use model::*;
pub use prompt_lease::*;
pub use readiness::*;
pub use receipt::*;
pub use regression_process::*;
pub use result_usage::*;
pub use spawn::*;

#[cfg(test)]
mod regression_process_tests;

#[cfg(all(test, target_os = "windows"))]
mod windows_containment_tests;

#[cfg(all(test, unix))]
mod unix_containment_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod dispatch_evidence_contract;
