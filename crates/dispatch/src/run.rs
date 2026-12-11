//! In-process dispatch flow shared by the `gal-dispatch` bin and `gal pipeline`.
//!
//! Extracted from the bin's `main` so the single `gal` binary can run a headless
//! dispatch without spawning a separate `gal-dispatch` executable (which is not in
//! the end-user release artifact). The safety gate (routing present +
//! executor available + authenticated) lives here, so both entry points share it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::cli::DispatchArgs;
use crate::cli::HostAttemptOpenOptions;
use crate::dispatch::{
    executor_readiness, prepare_receipt_path, receipt_snapshot_limit,
    render_dispatch_marker_suffix, render_routed_dispatch_marker_suffix,
    spawn_executor_with_context, AttemptContext, AttemptEvidence, CleanupDisposition,
    DispatchError, DispatchQuota, PreparedReceipt, Readiness, ReceiptSnapshot, SpawnConfig,
    TerminalState, LEASE_ROOT, RECEIPT_LEASE_CLEANUP_MARKER,
};

const REMOTE_RECEIPT_FRESHNESS_EXIT: i32 = 73;
const REMOTE_RECEIPT_FRESHNESS_MARKER: &str = "GAL_REMOTE_RECEIPT_FRESHNESS_FAILED";
static REMOTE_RECEIPT_LEASE_SEQ: AtomicU64 = AtomicU64::new(0);
const REMOTE_RECEIPT_POST_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_RECEIPT_OUTPUT_LIMIT: usize = 1024 * 1024;
use crate::executors::{self, SpecDelivery};
use crate::routing::{
    load_routing, load_routing_default, load_selected_route, load_selected_route_default,
    RouteEntry, RoutingTable, SelectedRoute,
};
use crate::stage::{DispatchMode, Phase};
use sha2::Digest;

mod entry;
mod host_abandon;
mod host_attempt;
mod host_hooks;
mod host_tier_update;
mod markers;
mod outcome;
mod remote;
mod routed_abandon;
mod spawn_config;

pub use entry::*;
pub use host_abandon::*;
pub use host_attempt::*;
pub use host_hooks::*;
pub use host_tier_update::*;
pub use markers::*;
pub use outcome::*;
pub use remote::*;
pub use routed_abandon::*;
pub use spawn_config::*;

#[cfg(test)]
mod host_attempt_marker_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod route_to_spawn_baseline_tests;

#[cfg(test)]
mod remote_dispatch_branch_tests;

#[cfg(test)]
mod remote_command_tests;

#[cfg(test)]
mod outcome_reason_tests;

#[cfg(test)]
mod research_worker_role_marker_tests;
