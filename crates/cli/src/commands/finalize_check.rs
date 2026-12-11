//! `gal finalize-check <plan-or-prompt> --receipt <path>` — finalize-internal,
//! deterministic zero-trust precondition checks.
//!
//! This subcommand is the mechanization lever for `/gal finalize`'s zero-trust
//! contract: the deterministic checks run here (in the binary) and emit a machine
//! `Receipt`, so finalize trusts the receipt rather than "the model ran it".
//! It is **finalize-internal**, not a public `/gal` control-plane command.
//!
//! Skeleton scope: argument parsing, the `Receipt` model, the exit-code contract
//! (any failed check → nonzero), and a deterministic stub receipt with no checks
//! wired yet. The individual deterministic checks land in follow-up tasks.

use super::finalize_hygiene::{
    check_contract_roster_parity, check_doc_link_resolution, check_project_md_bound,
    check_project_source_doc_existence, check_state_bound, is_gal_source_repo, HygieneMode,
};
#[cfg(test)]
use super::report_capture::receipt_envelope;
use super::support::repo_read::read_validated_bytes;
use super::test_engine_build::ebuild_run_contained;
use gal_engine::ExitCode;
use pipeline::doc_config::locate_authoritative_commands;
#[cfg(test)]
use pipeline::finalize_command_run::is_compile_command;
use pipeline::finalize_command_run::{command_deadline, command_run_summary, CommandRun};
use pipeline::finalize_evidence_view::{
    review_evidence_diff_section, review_evidence_stage_kind, review_evidence_streams,
    ReviewDiffFile, ReviewEntry, ReviewStageKind, ReviewStream,
};
use pipeline::finalize_mode::review_section_body;
use pipeline::finalize_review::{
    finalize_review_block, is_separator_md_row, review_approves_landing,
    review_claims_defines_test, review_claims_table, ReviewIndependenceRule,
    DISPATCHED_REVIEW_INDEPENDENCE, RETIRED_SAME_RUNTIME_INDEPENDENCE, REVIEW_VERDICT_COLUMNS,
};
use pipeline::receipt::{
    checked_task_ids, render_receipt_envelope, split_md_row, CheckOutcome, CheckState, Receipt,
    ReceiptEnvelope,
};
use pipeline::repair_catalog::{format_disposition_line, nominate_with, CheckValidator};
#[cfg(test)]
use pipeline::repair_catalog::{RepairContext, RepairTarget};
use pipeline::support::receipt_path::resolve_receipt_path;
use pipeline::task_spec::claims_table::{parse_claims, ClaimProof, ClaimRow};
use pipeline::task_spec::{l3_rows_needing_review, l3_rows_without_code_path, merge_l3_verdicts};
use regex::Regex;
use sha2::Digest;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod finalize_mode;
mod gate;
mod gate_started;
mod receipt;
mod repo_checks;
mod review_claims;
mod review_evidence;
mod selected_commands;

use super::support::finalize_progress::*;
use finalize_mode::*;
pub(crate) use gate::*;
pub(crate) use gate_started::*;
pub(crate) use receipt::*;
pub(crate) use repo_checks::*;
pub(crate) use review_claims::*;
pub(crate) use review_evidence::*;
pub(crate) use selected_commands::*;

/// Rerun the finalize gate's own check on candidate bytes for the format repair. `false` when the bytes are
/// not UTF-8 or the check is not one this gate repairs.
/// A finalize review needs the command selection the full-mode receipt recorded for `target`.
pub(crate) fn repair_check_passes(
    check: &str,
    bytes: &[u8],
    repo_root: &Path,
    target: Option<&str>,
) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    if check != "finalize-review-shape" {
        return false;
    }
    let selected =
        target.and_then(|target| recorded_selection_commands(repo_root, Path::new(target)));
    evaluate_finalize_review_for_selection(
        text,
        repo_root,
        ReviewIndependenceRule::Any,
        selected.as_deref(),
    )
    .state
        == CheckState::Pass
}

#[cfg(test)]
mod tests;
