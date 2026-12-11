use super::*;

/// Version of the `--json` document layout.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

pub const UNAVAILABLE: &str = "the usage store keeps snapshot manifests, not observation bodies, so factual rows and totals cannot be rebuilt";

/// Parsed `gal usage report` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub run_id: String,
    pub snapshot_id: Option<String>,
    pub assessment_id: Option<String>,
    pub json: bool,
}

/// Failure that ends the report before any output.
#[derive(Debug, PartialEq, Eq)]
pub enum ReportError {
    /// Invalid selection or input. Exits with the usage code.
    Usage(String),
    /// Storage or integrity failure. Exits with the error code.
    Integrity(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Complete,
    Partial,
    Unavailable,
    Conflict,
}

/// Quantity of one row or subtotal. Token counts and money amounts keep their own shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Quantity {
    Tokens(u64),
    Money {
        amount: String,
        unit: String,
        kind: &'static str,
    },
}

impl Quantity {
    pub fn of_amount(amount: &Amount) -> Self {
        match amount {
            Amount::Tokens(count) => Self::Tokens(*count),
            Amount::Money(money) => Self::of_money(money),
        }
    }

    pub fn of_money(money: &MoneyAmount) -> Self {
        Self::Money {
            amount: money.amount.to_string(),
            unit: unit_name(&money.unit).to_owned(),
            kind: kind_name(&money.kind),
        }
    }

    pub fn render(&self) -> String {
        match self {
            Self::Tokens(count) => count.to_string(),
            Self::Money { amount, unit, kind } => format!("{amount} {unit} {kind}"),
        }
    }
}

pub struct Document {
    pub schema_version: u32,
    pub status: Status,
    pub status_reason: Option<String>,
    pub run_id: String,
    /// Orchestrator binding or its unavailable reason. `None` when the run has no preflight receipt.
    pub orchestrator: Option<OrchestratorView>,
    pub snapshot: SnapshotView,
    pub observations: Vec<ObservationDigest>,
    pub factual: Factual,
    pub account: AccountView,
    pub assessment: Option<AssessmentView>,
    pub history: History,
}

pub struct SnapshotView {
    pub snapshot_id: String,
    pub record_digest: String,
    pub reconciliation_version: u32,
    pub rate_set_digest: Option<String>,
}

pub struct History {
    pub snapshot_ids: Vec<String>,
    pub assessment_ids: Vec<String>,
    pub stale_assessment_ids: Vec<String>,
}

pub enum Factual {
    Rebuilt {
        cutoff_unix_ms: u64,
        elapsed: ElapsedView,
        rows: Vec<RowView>,
        totals: Vec<TotalView>,
        tasks: Vec<TaskView>,
    },
    Unavailable {
        reason: String,
    },
}

pub struct ElapsedView {
    pub intervals_in_scope: usize,
    pub intervals_after_cutoff: usize,
    pub wall_ms: Option<u64>,
    pub summed_ms: Option<u64>,
    pub incomparable_remote_attempts: Vec<String>,
}

pub struct RowView {
    pub observation_id: String,
    pub metric: String,
    pub reported: Option<Quantity>,
    pub contributed: Option<Quantity>,
    pub basis: Option<&'static str>,
    pub treatment: &'static str,
    pub reason: Option<String>,
    pub allocation: AllocationView,
}

pub enum AllocationView {
    Task {
        plan_id: Option<String>,
        task_id: String,
    },
    Unallocated {
        reason: String,
    },
}

pub struct TaskView {
    pub plan_id: Option<String>,
    pub task_id: String,
    pub totals: Vec<TotalView>,
}

pub struct TotalView {
    pub scope: &'static str,
    pub basis: String,
    pub total: Option<Quantity>,
    pub complete: bool,
    pub reason: Option<String>,
    pub coverage: CoverageView,
    pub cutoff_unix_ms: u64,
}

pub struct CoverageView {
    pub included: usize,
    pub excluded: usize,
    pub non_additive: usize,
    pub unknown: usize,
    pub unallocated: usize,
}

pub struct AssessmentView {
    pub assessment_id: String,
    pub snapshot_id: String,
    pub author: String,
    pub session_id: String,
    pub model: String,
    pub recorded_at_unix_ms: u64,
    pub supersedes: Option<String>,
    pub useful_work_rule: String,
    pub assignments: Vec<AssignmentView>,
    pub residuals: Vec<ResidualView>,
    pub bases: Option<Vec<BasisView>>,
    pub bases_reason: Option<String>,
    pub unproven_residuals: Vec<UnprovenView>,
}

pub struct AssignmentView {
    pub contribution_id: String,
    pub outcome: Outcome,
    pub reason: String,
    pub evidence: Vec<String>,
}

pub struct ResidualView {
    pub parent_contribution_id: String,
    pub covered_contribution_ids: Vec<String>,
    pub outcome: Outcome,
    pub reason: String,
    pub evidence: Vec<String>,
}

pub struct BasisView {
    pub basis: String,
    pub total: Quantity,
    pub accepted: Quantity,
    pub support: Quantity,
    pub unused: Quantity,
    pub unresolved: Quantity,
    pub completeness: &'static str,
    pub accepted_ratio: Option<RatioView>,
    pub ratio_reason: Option<String>,
}

pub struct RatioView {
    pub value: String,
    pub completeness: &'static str,
}

pub struct UnprovenView {
    pub parent_contribution_id: String,
    pub reason: String,
}

/// Account capacity of the run's latest quota revision. Quota is shared account state, so it
/// is shown beside the cost rows and never adds to them.
pub struct AccountView {
    pub revision_id: Option<String>,
    pub revision_ids: Vec<String>,
    pub reason: Option<String>,
    pub scopes: Vec<ScopeView>,
}

/// One account scope and bucket. Every attempt that reads it is listed under this one entry.
pub struct ScopeView {
    pub scope: Vec<(&'static str, Option<String>)>,
    pub bucket: String,
    pub window: FieldView,
    pub utilization: FieldView,
    pub used: FieldView,
    pub remaining: FieldView,
    pub limit: FieldView,
    pub observed_at_unix_ms: Option<u64>,
    pub collected_at_unix_ms: u64,
    pub acquisition: AcquisitionView,
    pub freshness: &'static str,
    pub query: Option<QueryView>,
    pub attempts: Vec<LinkedAttempt>,
}

/// One quota value. A missing value keeps the state and the reason that explain it.
pub struct FieldView {
    pub state: &'static str,
    pub value: Option<(Value, String)>,
    pub reason: Option<String>,
}

pub struct AcquisitionView {
    pub state: &'static str,
    pub reason: Option<String>,
}

pub struct QueryView {
    pub method: String,
    pub duration_ms: u64,
}

/// One attempt's link to the scope it read, with its own return reference.
pub struct LinkedAttempt {
    pub attempt_id: String,
    pub observation_id: String,
    pub reference: ReferenceView,
}

pub struct ReferenceView {
    pub state: &'static str,
    pub revision_id: Option<String>,
    pub observation_digest: Option<String>,
    pub reason: Option<String>,
}

/// Observations of one scope and bucket. The representative is the latest one collected.
pub struct ScopeGroup {
    pub order: (u64, String),
    pub observation: QuotaObservation,
    pub attempts: Vec<LinkedAttempt>,
}

pub const NO_QUOTA: &str = "no quota revision is recorded for this run";
