//! Deterministic continuation authority for an active pipeline invocation.
//!
//! This is deliberately a small, internal checker.  It consumes durable prompt
//! state and receipts; it never treats conversational claims as evidence.
//!
//! Classification success is independent from terminal response authorization.
#![allow(dead_code, clippy::unnecessary_map_or)]

use super::converge_check::{check_three_surface_and_task, dispatch_phases_for};
use super::pipeline_execution::binding_path_text;
use crate::commands::run_state::attempt_log::scan_plan_log_dir;
use crate::commands::run_state::audit_requirement::{
    audit_requirement_line, prompt_audit_requirement,
};
use crate::commands::run_state::log_dir::resolve_log_dir_override;
use crate::commands::run_state::prompt_status::check_task_commit;
use gal_engine::ExitCode;
use pipeline::converge_phase::{check_cursor_cleared, classify_phase, PhaseOutcome, PhaseVerdict};
use pipeline::coordinator::{
    CheckpointKind, CheckpointReceipt, ContinuationProfile, CoordinatorState,
};
#[cfg(test)]
use pipeline::handback::expected_producer;
use pipeline::handback::{
    checked_projection, complete_must_haves, coordinator_stop_tuple, design_stop_can_override,
    handback_termination, parse_key_values, path_matches, render, stop_archive_dir, task_id,
    valid_continue_action, valid_head, valid_human, valid_sha256, value, GoalBindingEvaluation,
    GoalBindingResult, HandbackTuple, StopAtState, DECISIONS, NO_CONTINUE_ACTION,
    RUN_GOAL_BACKWARD_VERIFICATION,
};
use pipeline::prompt_status::{current_task_value, CurrentTaskValue};
use pipeline::receipt::checked_task_ids;
use pipeline::receipt::CheckState;
use pipeline::stop_reason::HUMAN_REASONS;
use pipeline::support::receipt_path::resolve_receipt_path;
use pipeline::support::worktree_root::resolve_worktree_root;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod classify;
mod convergence;
mod entry;
mod goal_binding;
mod host_dispatch;
mod human;

use classify::*;
use convergence::*;
pub(crate) use entry::*;
use goal_binding::*;
use host_dispatch::*;
pub(crate) use human::*;

#[cfg(test)]
mod tests;
