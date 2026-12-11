use super::run_state::evidence_record::{
    entries, entry_id, event, now, receipt_field, CaptureError,
};
use super::run_state::orchestrator::{bind_orchestrator, OrchestratorRecord};
use super::run_state::run_binding::{
    generation_id, resolve_run, retired_record, run_generations, scope_entry, RunAssociation,
    TERMINAL_EVENT,
};
use fs2::FileExt;
use pipeline::coordinator::AttemptOwnership;
#[cfg(not(test))]
use pipeline::report::metrics::correction_effectiveness;
use pipeline::support::file_lock::{wait_for_file_lock, LockWait, LOCK_TIMEOUT};
use pipeline::{
    report::{
        metrics::{CorrectionScope, MetricInput},
        read_design_roster_version, EvidenceMembership, EvidenceRecord, EvidenceStore,
        FrozenInputs, ScopedEvidence,
    },
    usage::{digest_bytes, store::record_digest, StoreError},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
use tests::observe_correction_effectiveness as correction_effectiveness;

mod archive_proof;
mod archive_sources;
mod archived_handoff;
mod archived_pin;
mod archived_receipt;
mod boundary_archive;
mod cleanup;
mod corrections;
mod criterion;
mod criterion_observation;
mod observation;
mod operation_lock;
mod pipeline_observation;
mod receipt_envelope;
mod receipt_observation;
mod run_archive_items;
mod run_archive_publish;
mod run_archive_select;
mod terminal;

pub(crate) use archive_proof::*;
pub(crate) use archive_sources::*;
pub(crate) use archived_handoff::*;
pub(crate) use archived_pin::*;
pub(crate) use archived_receipt::*;
pub(crate) use boundary_archive::*;
pub(crate) use cleanup::*;
pub(crate) use corrections::*;
pub(crate) use criterion::*;
pub(crate) use criterion_observation::*;
pub(crate) use observation::*;
pub(crate) use operation_lock::*;
pub(crate) use pipeline_observation::*;
pub(crate) use receipt_envelope::*;
pub(crate) use receipt_observation::*;
pub(crate) use run_archive_items::*;
use run_archive_publish::*;
use run_archive_select::*;
pub(crate) use terminal::*;

#[cfg(test)]
mod tests;
