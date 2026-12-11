//! Immutable governance evidence in the Git common directory.
pub mod design;
pub mod evidence;
pub mod metrics;
pub mod store;

pub use evidence::{
    artifact_snapshot, criterion_status, embedded_roster, parse_design_roster_version,
    read_design_roster_version, validate_artifact_path, ArtifactSnapshot, ArtifactState,
    ArtifactValidity, CriterionBinding, CriterionDeclaration, CriterionMapping, CriterionPayload,
    CriterionRow, CriterionSecurity, CriterionSource, CriterionStatus, CriterionTestPlan,
    DesignRosterVersion, EvidenceRecord,
};
pub use metrics::{
    aggregate_runs, cost_efficiency, cost_efficiency_with_inputs, failure_recovery,
    incident_catalog, AttemptOutcome, CostAccountingInputs, CostEfficiency, CostMeasure,
    FailureIncident, FailureRecovery, IncidentAttempt, IncidentCatalog, IncidentReference,
    Intervention, MetricCoverage, MetricInput, MetricResult, MetricState, MoneyBasis,
    MoneyEfficiency, RecoveryStatus, RunAggregate,
};
pub use store::{
    freeze_inputs, freeze_inputs_at, EvidenceMembership, EvidenceStore, FreezeError, FrozenInputs,
    MissingReference, ScopedEvidence,
};
