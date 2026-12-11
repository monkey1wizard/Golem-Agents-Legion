//! task_spec: port of `scripts/common/New-TaskSpec.ps1`.
//!
//! Assembles a compact, self-contained task spec from an execution prompt so a
//! secondary headless CLI has just enough context to act on one `T-NN` task
//! without reading the full codebase. The "small-context" upgrade is captured by
//! two behaviors, both ported here:
//! - multi-line task block extraction (the whole `T-NN` bullet incl. indented
//!   sub-bullets, up to the next top-level task), and
//! - per-task affected-file convergence (backtick-quoted paths named inside the
//!   task block, falling back to the full `## Files to Create or Modify` list).
//!
//! Extraction is pure (operates on the prompt text); git/clock/routing context is
//! passed in by the caller so the assembly stays deterministic and testable.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{report::CriterionBinding, PipelineError};
use claims_table::{ClaimProof, ClaimRow};
use thiserror::Error;

pub mod claims_table;

mod assemble;
mod extract;
mod finalize_review;
mod l3;
mod payload;
mod plan_task;
mod verdict;
mod visible_lines;

pub use assemble::*;
pub use extract::*;
pub use finalize_review::*;
pub use l3::*;
pub use payload::*;
pub use plan_task::*;
pub use verdict::*;
pub use visible_lines::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod finalize_review_tests;

#[cfg(test)]
mod l3_review_tests;

#[cfg(test)]
mod audit_scope_tests;
