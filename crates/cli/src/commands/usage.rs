//! `gal usage report` reads one run's stored accounting records and never writes.
//! `gal usage collect` appends the observations that a bound native source adds to
//! the run, as a new snapshot. `gal usage assess` appends one judgment on an existing
//! snapshot. Neither command rewrites a record.
//!
//! The report reads published records only. It never collects native evidence,
//! never reprices, and never rewrites a record. Factual rows exist only when a
//! reconciliation rebuilds the selected snapshot exactly. The usage store keeps
//! snapshot manifests, not observation bodies, so a report without a rebuild
//! says that its rows and totals are unavailable.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use dispatch::dispatch::DispatchQuota;
use dispatch::host_session::HostSessionRef;
use dispatch::host_usage::{
    collect as collect_host_usage, HostRoots, HostUsageCursor, HostUsageError, HostUsagePage,
    HostUsageRole, UsageWindow,
};
use gal_engine::ExitCode;
use pipeline::usage::binding::{RunIdentity, RUN_MANIFEST_VERSION};
use pipeline::usage::pricing::RateSet;
use pipeline::usage::reconcile::{ObservationRecord, Reconciliation};
use pipeline::usage::report::collect::{
    fill_host_identity, is_binding_observation_id, parse_binding, price_observations, read_source,
    render_collection, role_name, same_run_identity, Binding, CollectionReport, SourceRead,
    ORCHESTRATOR_BILLING_MODE,
};
use pipeline::usage::report::document::{build_document, document_value};
use pipeline::usage::report::judgment::{
    render_assessment_written, write_assessment, AssessRequest,
};
use pipeline::usage::report::render::{render_text, store_error, OrchestratorView};
use pipeline::usage::report::views::{ReportError, Request};
use pipeline::usage::store::{Publication, UsageStore};
use pipeline::usage::{digest_bytes, UsageSnapshot};
use serde_json::json;

use super::run_state::orchestrator::{self, OrchestratorRecord};
use super::usage_capture::{self, CaptureError};
use pipeline::stop_reason::is_stop_reason;

mod assess;
mod collect;
mod render;
mod subcommands;
mod views;

pub(crate) use assess::*;
pub(crate) use collect::*;
use render::*;
pub(crate) use subcommands::*;
use views::*;

#[cfg(test)]
mod tests;
