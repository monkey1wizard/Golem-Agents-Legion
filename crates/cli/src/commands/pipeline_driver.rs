//! Guarded Codex pipeline entry and preflight latch.

#[cfg(test)]
use crate::commands::dispatch::phase_evidence::{
    criterion_artifact_paths, PhaseEvidenceCapture, PipelineSafety, WorkdirObservationSample,
};
use crate::commands::dispatch::phase_evidence::{
    observe_host_phase, structured_security_gate, EvidenceRejection,
};
use crate::commands::report_capture::atomic_write;
use crate::commands::run_state::bounded_record::{read_bounded, MAX_RECORD};
#[cfg(test)]
use crate::commands::run_state::custody::fail_next_custody_owner_write;
use crate::commands::run_state::custody::{EntryLock, OperationCustody};
use crate::commands::run_state::plan_input::safe_scope;
use crate::commands::run_state::run_binding::coordinator_execution_binding;
#[cfg(test)]
use dispatch::dispatch::{TerminalState, WorktreeObservation, WorktreeObservationStatus};
use gal_engine::ExitCode;
use pipeline::coordinator::{
    AttemptOwnership, CheckpointKind, CheckpointReceipt, ContinuationProfile, CoordinatorState,
    NextAction, OperationRecoveryFacts, OperationRecoveryRequest, OwnerObservation,
    RecoveryOperationKind, ResumeHostSubagent,
};
use pipeline::task_spec::{audit_verdict, test_verdict};
use serde_json::{json, Value};
#[cfg(test)]
use sha2::Digest;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod continuation;
mod custody;
mod entry;
mod evidence;
mod host_follow_up;
mod implement;
mod phase_dispatch;
mod recovery_input;
mod redispatch;
mod resend;
mod retry_handoff;
mod state_io;
mod task_submit;

use continuation::*;
pub(in crate::commands) use custody::*;
pub(crate) use entry::*;
use evidence::*;
use host_follow_up::*;
use implement::*;
use phase_dispatch::*;
pub(crate) use recovery_input::*;
use redispatch::*;
use resend::*;
pub(in crate::commands) use retry_handoff::*;
use state_io::*;
use task_submit::*;

#[cfg(test)]
mod tests;
