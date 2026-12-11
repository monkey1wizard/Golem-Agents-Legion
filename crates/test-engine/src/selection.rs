//! Test selection for `gal test-run`. Turns a task, an affected diff or a previous failure
//! record into one selection set with a reason per unit. A unit names a package, a target
//! selector and a filter. A ledger keeps what each change of a diff got: a unit, an issue or a
//! note. A change is open when it is left with none of them, or when its units do not run enough,
//! as for a line outside every function, a use of a function name in a target root file, or a path
//! of a procedural macro package. For an open
//! change the task and failures modes write a no-tests note and select nothing more. The affected
//! mode selects every test of the targets that own its path, and reports a scope-gap when it can
//! select none. A changed line under a cfg gate that this platform leaves out gets a note and no
//! unit, and a change inside a doc comment example that rustdoc runs is an issue.

pub use crate::cargo_test_commands::mask_source;
use crate::cargo_test_commands::{
    self as cargo_tests, is_identifier_char, selection_mask, CargoImpactGraph,
    CargoImpactSelection, CargoTestCommand, CargoTestTarget, SelectionUnit, UnitKind,
};
use crate::run::{plan_scope_key, testrun_git_command, Issue, IssueKind, Note, NoteKind, RunMode};
use pipeline::task_spec::claims_table::{scan_claims, ClaimProof, ClaimScan};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

mod cfg_gate;
mod claims;
mod code_changes;
mod doc_examples;
mod doc_units;
mod git_graph;
mod model;
mod modes;
mod name_scan;
mod parse;
mod previous;
mod test_marks;

use cfg_gate::*;
pub use claims::*;
use code_changes::*;
use doc_examples::*;
pub use doc_units::*;
pub use git_graph::*;
pub use model::*;
pub use modes::*;
pub use name_scan::*;
pub use parse::*;
pub use previous::*;
pub use test_marks::*;

#[cfg(test)]
mod tests;
