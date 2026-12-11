//! Finalize test selection and test rows for `gal finalize-check`.
//!
//! Finalize never runs a declared test command itself. It selects test engine units: the units
//! that the engine selects for the branch diff, plus the units of the Acceptance commands of each
//! task whose results cannot be reused. A task's results are reused when the task-level evidence
//! query passes on the HEAD tree. Otherwise its units run, and the receipt states the query reason
//! and every missed unit. Finalize drops the documentation check units and their issues, because it
//! selects and runs the documentation commands itself. It skips a changed path that no package owns
//! and that is no document, and lists that path.
//!
//! The test engine runs the selection once. One build serves a commit, a unit that already passed
//! is cited, and each unit has the engine's own time limit. The round lists every failed unit and
//! every engine issue. Nothing is rerun in the same round, and no failure becomes advisory.
//! Non-test commands such as clippy and fmt run unchanged.
//!
//! A `Cargo.lock` or Rust toolchain change, a change to the root `Cargo.toml`, `.cargo/config`
//! or `.cargo/config.toml`, or an explicit owner request makes the engine select the whole suite
//! in round 1. A root `Cargo.lock` that only changes workspace member versions does not.
//!
//! Every gate run that tested something is one round of the round ledger, a file under the git
//! common dir that `gal pipeline-clean` and a worktree removal keep. Round 1 selects the tests of
//! the branch diff. Round 2 and round 3 select only the failures of the round before plus the
//! units that the fix diff affects, with every candidate test where the engine cannot decide, and
//! never switch to the whole suite. The same HEAD, toolchain and whole-suite request replay the
//! recorded results without a launch. A changed toolchain, or a whole-suite request that is new
//! in round 1, reruns the same round. There is no fourth round: finalize then stops for human
//! intervention, as it does for a ledger it cannot read or whose HEAD is no ancestor of HEAD.
//!
//! The tests of the integration merge step belong to the round of the gate. When the last round
//! ran at the gate HEAD, the merge step updates it in place: its HEAD becomes the merged HEAD, and
//! a merge sub-record holds the selection and the failures of the step. A gate that recorded no
//! round leaves the merge step to open one under the same limit. The same gate HEAD at the same
//! merged HEAD replays the sub-record. From round 2 on the merge step selects the failures of the
//! round plus the units that the merge diff affects.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::test_engine::{
    run_selected, testrun_ledger_id_covers, testrun_merge_precheck, Issue, IssueKind, RunInput,
    RunMode,
};
use super::test_engine_precheck::{run_precheck, PrecheckRequest};
use super::test_engine_selection::{
    affected_units, failed_selection_units, issue_from_text, run_selection,
    run_selection_with_claims, select_failures_from, selection_claims_path,
    selection_doc_units_issue, selection_empty_after_removals_issue, Selection, SelectionRequest,
};
use super::test_evidence_query::{query_task_evidence, TaskQueryMiss, TaskQueryRequest};
use ::test_engine::cargo_test_commands::{
    declared_units, number_units, parse_acceptance, task_commands, CargoImpactSelection,
    CargoTestCommand, SelectionUnit, UnitKind,
};
#[cfg(test)]
use ::test_engine::finalize_rounds::RoundReview;
use ::test_engine::finalize_rounds::{
    ledger_round_failures, rounds_candidates, rounds_cell_text, rounds_decide,
    rounds_exhausted_message, rounds_invalid_message, rounds_recorded_rows, rounds_replayed_plan,
    rounds_still_reported, rounds_stop_plan, LedgerIssue, MergeWrite, PlanAction, PlanInputs,
    PlannedTests, RoundLedger, RoundRecord, RoundStep, RoundWrite, RoundsLedger, RoundsMember,
    ScopedTests, TestUnitDigest, FINALIZE_RUN_POINTER, ROUNDS_DIRECTORY, ROUNDS_LIMIT,
    ROUNDS_VERSION,
};
use pipeline::receipt::{CheckOutcome, CheckState};

mod members;
mod planning;
mod rounds_decide;
mod rounds_run;
mod scope_model;

pub(crate) use members::*;
use planning::*;
pub(crate) use rounds_decide::*;
pub(crate) use rounds_run::*;
pub(crate) use scope_model::*;

#[cfg(test)]
mod tests;
