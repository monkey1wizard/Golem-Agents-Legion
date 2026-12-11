//! The machine receipt of a deterministic gate and the plan tables a gate reads. Nothing here
//! starts a process or reads a run state, so every crate above `pipeline` can use it directly.

pub mod envelope;
pub mod plan_table;
pub mod test_plan_table;

pub use envelope::{parse_receipt_envelope, render_receipt_envelope, ReceiptEnvelope};
pub use plan_table::{
    checked_task_ids, split_md_row, task_checkbox_projection, TaskCheckboxProjection,
};

/// Terminal state of a single check. Advisory checks ran and reported a
/// non-blocking finding, so they do not prevent the receipt from passing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckState {
    /// Ran and passed.
    Pass,
    /// Ran and reported a non-blocking finding.
    Advisory,
    /// Ran and failed.
    Fail,
    /// Could not run (e.g. no authoritative command declared); never a silent pass.
    NotRun,
}

impl CheckState {
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckState::Pass => "pass",
            CheckState::Advisory => "advisory",
            CheckState::Fail => "fail",
            CheckState::NotRun => "not-run",
        }
    }
}

/// One check's machine-captured outcome.
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    /// Stable check id, e.g. `authoritative-command`, `commit-existence`.
    pub name: String,
    /// The command or operation performed (for audit), if any.
    pub command: Option<String>,
    pub state: CheckState,
    /// One-line summary or content hash that explains the outcome.
    pub summary: String,
}

/// The machine receipt finalize reads as its sole pass-basis. Shared by every
/// deterministic check subcommand (`boundary-check`, `converge-check`,
/// `planning-check`, `prompt-check`, `refining-check`, `pipeline-preflight`,
/// `finalize-check`) — this struct stays check-family-agnostic. Finalize's
/// full/hygiene-only mode line is rendered separately by
/// `render_finalize_receipt`, not baked in here.
#[derive(Debug, Clone, Default)]
pub struct Receipt {
    pub checks: Vec<CheckOutcome>,
}

impl Receipt {
    /// A receipt passes when every check passed or reported a non-blocking
    /// advisory. An empty receipt (no checks wired yet) passes vacuously;
    /// `Fail` and `NotRun` never pass.
    pub fn passed(&self) -> bool {
        self.checks
            .iter()
            .all(|c| matches!(c.state, CheckState::Pass | CheckState::Advisory))
    }
}
