//! Behavior of the shared accounting capture helper.
//!
//! The helper is compiled from its source file, so these tests run the production code
//! without a provider session, login, or installed executor.

#[path = "../src/commands/usage_capture.rs"]
#[allow(dead_code)]
mod usage_capture;

use dispatch::usage::{UsageCategory, UsageObservation};
use pipeline::usage::reconcile::{Allocation, TaskKey};
use pipeline::usage::{SnapshotEvidence, StoreError, UsageSnapshot, UsageStore};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use usage_capture::{AttemptUsage, CaptureError};

const NOW: u64 = 1_792_000_000_000;
const RUN: &str = "run-capture";
const PLAN: &str = "plan-capture";

fn output_observation(output: u64) -> dispatch::usage::UsageObservation {
    serde_json::from_value(json!({
        "tokens": {
            "output": {
                "count": {
                    "value": { "state": "reported", "value": output },
                    "semantics": "delta",
                    "descendants": "own",
                    "window": { "start_unix_ms": 1000, "end_unix_ms": 2000 }
                },
                "relation": { "kind": "exclusive" }
            }
        }
    }))
    .expect("output observation is valid")
}

fn attempt(attempt_id: &str, output: u64) -> AttemptUsage {
    AttemptUsage {
        attempt_id: attempt_id.to_owned(),
        observations: vec![output_observation(output)],
        elapsed_ms: Some(5_000),
    }
}

fn store() -> (TempDir, UsageStore) {
    let directory = TempDir::new().expect("temp dir");
    let store = UsageStore::open(directory.path()).expect("store opens");
    (directory, store)
}

fn snapshot_ids(store: &UsageStore) -> Vec<String> {
    usage_capture::record_ids::<UsageSnapshot>(store, RUN).expect("snapshots list")
}

/// The snapshot the factual reader would show, rebuilt from its stored evidence.
fn rebuilt_output_total(store: &UsageStore, snapshot_id: &str) -> Option<u64> {
    let reconciled = store
        .rebuild_reconciliation(RUN, snapshot_id)
        .expect("evidence rebuilds the snapshot");
    reconciled.run.token(UsageCategory::Output).total
}

#[test]
fn failed_attempt_and_resumed_success_total_160_after_recovery() {
    let (_directory, store) = store();
    let failed = usage_capture::capture_attempt(&store, RUN, &attempt("attempt-failed", 100), NOW)
        .expect("failed attempt captures");
    let resumed =
        usage_capture::capture_attempt(&store, RUN, &attempt("attempt-resumed", 60), NOW + 60_000)
            .expect("resumed attempt captures");

    assert_eq!(failed.new_observations, 1);
    assert_eq!(resumed.new_observations, 1);
    assert_eq!(resumed.run_observations, 2);
    let latest = resumed
        .snapshot_id
        .expect("resumed attempt publishes a snapshot");
    assert!(snapshot_ids(&store).contains(&latest));
    assert_eq!(rebuilt_output_total(&store, &latest), Some(160));

    let stored: UsageSnapshot = store.read(RUN, &latest).expect("snapshot reads");
    let rebuilt = store
        .rebuild_reconciliation(RUN, &latest)
        .expect("rebuild succeeds")
        .snapshot(&latest, None);
    assert_eq!(
        rebuilt, stored,
        "the rebuild reproduces the stored snapshot"
    );
}

#[test]
fn bound_cutoff_stays_explicit_through_recovery_and_replay() {
    let (_directory, store) = store();
    let first = usage_capture::capture_attempt(&store, RUN, &attempt("attempt-failed", 100), NOW)
        .expect("failed attempt captures");
    let recovered =
        usage_capture::capture_attempt(&store, RUN, &attempt("attempt-resumed", 60), NOW + 60_000)
            .expect("resumed attempt captures");
    assert_eq!(first.cutoff_unix_ms, NOW);
    assert_eq!(recovered.cutoff_unix_ms, NOW + 60_000);

    let latest = recovered.snapshot_id.expect("snapshot published");
    let evidence: SnapshotEvidence = store.read(RUN, &latest).expect("evidence reads");
    assert_eq!(evidence.cutoff_unix_ms, NOW + 60_000);

    let replay =
        usage_capture::capture_attempt(&store, RUN, &attempt("attempt-resumed", 60), NOW + 120_000)
            .expect("replayed attempt captures");
    assert_eq!(replay.new_observations, 0);
    assert_eq!(replay.snapshot_id, None, "a replay publishes nothing");
    assert_eq!(
        replay.cutoff_unix_ms,
        NOW + 60_000,
        "the cutoff does not move"
    );
    assert_eq!(snapshot_ids(&store).len(), 2);
}

#[test]
fn conflicting_observation_content_is_refused_and_publishes_nothing() {
    let (_directory, store) = store();
    usage_capture::capture_attempt(&store, RUN, &attempt("attempt-a", 100), NOW)
        .expect("first capture publishes");
    let before = snapshot_ids(&store);

    let error = usage_capture::capture_attempt(&store, RUN, &attempt("attempt-a", 60), NOW + 1)
        .expect_err("the same observation id with other content is a conflict");
    assert!(matches!(error, CaptureError::Conflict(ref id) if id == "attempt-a-0000"));
    assert_eq!(snapshot_ids(&store), before);
}

/// An observation whose identity holds exactly the given fields, and whose models are null.
fn observation_with_identity(identity: serde_json::Value) -> UsageObservation {
    let mut observation = output_observation(100);
    observation.identity = serde_json::from_value(identity).expect("identity is valid");
    observation
}

/// An executor log with the given header lines, then one complete usage block of the
/// observations, in the layout the dispatch writer uses.
fn write_log(path: &Path, header: &str, observations: &[UsageObservation]) -> PathBuf {
    let encoded = serde_json::to_string(observations).expect("observations encode");
    fs::write(
        path,
        format!(
            "GAL-DISPATCH-LOG v1\n{header}usage_extension:  v1\n\
             usage_collection: complete\n\
             usage_elapsed_ms: 5000\n\
             usage_observations: {encoded}\n---STDOUT---\n"
        ),
    )
    .expect("log writes");
    path.to_path_buf()
}

/// Captures one attempt log through the production entry point. The temporary directory
/// serves as both the git common directory and the workdir.
fn capture_logged(directory: &Path, attempt_id: &str, log: &Path) {
    usage_capture::capture_logged_attempt(
        directory,
        directory,
        RUN,
        PLAN,
        attempt_id,
        Some(log),
        None,
    )
    .expect("the logged attempt captures");
}

/// The stored evidence of the latest usage snapshot of the run.
fn latest_evidence(directory: &Path) -> (UsageStore, String, SnapshotEvidence) {
    let store = UsageStore::open(directory).expect("store reopens");
    let latest = usage_capture::record_ids::<UsageSnapshot>(&store, RUN)
        .expect("snapshots list")
        .into_iter()
        .last()
        .expect("snapshot published");
    let evidence: SnapshotEvidence = store.read(RUN, &latest).expect("evidence reads");
    (store, latest, evidence)
}

/// The attempt-usage evidence records of the run.
fn attempt_usage_records(directory: &Path) -> Vec<pipeline::report::EvidenceRecord> {
    let store = pipeline::report::EvidenceStore::open(directory).expect("evidence store opens");
    store
        .list_page(RUN, None, 256)
        .expect("evidence lists")
        .entries
        .into_iter()
        .map(|entry| store.read(RUN, &entry.record_id).expect("record reads"))
        .filter(|record| record.source_kind == "attempt-usage")
        .collect()
}

#[test]
fn logged_attempt_with_a_usage_block_publishes_a_snapshot() {
    let directory = TempDir::new().expect("temp dir");
    let log = write_log(
        &directory.path().join("attempt.log"),
        "",
        &[output_observation(100)],
    );

    capture_logged(directory.path(), "attempt-log", &log);

    let (store, latest, evidence) = latest_evidence(directory.path());
    assert_eq!(evidence.observations.len(), 1);
    assert_eq!(rebuilt_output_total(&store, &latest), Some(100));
}

#[test]
fn logged_attempt_without_a_usage_block_records_the_gap_and_publishes_no_snapshot() {
    let directory = TempDir::new().expect("temp dir");
    let log = directory.path().join("plain.log");
    fs::write(&log, "GAL-DISPATCH-LOG v1\n---STDOUT---\n").expect("log writes");

    capture_logged(directory.path(), "plain", &log);

    let store = UsageStore::open(directory.path()).expect("store reopens");
    let snapshots = usage_capture::record_ids::<UsageSnapshot>(&store, RUN).expect("list works");
    assert!(
        snapshots.is_empty(),
        "a log without a usage block captures no usage"
    );
    let records = attempt_usage_records(directory.path());
    assert_eq!(records.len(), 1, "the attempt still records its usage gap");
    let content = &records[0].content;
    assert_ne!(content["completeness"], "complete");
    let reasons = content["reasons"].as_array().expect("reasons list");
    assert!(
        reasons
            .iter()
            .any(|reason| reason == "usage block absent or attempt not started"),
        "{reasons:?}"
    );
}

#[test]
fn logged_attempt_fills_null_identity_from_the_header_and_allocates_the_task() {
    let directory = TempDir::new().expect("temp dir");
    let log = write_log(
        &directory.path().join("attempt.log"),
        "task_id:         task-a\n\
         phase:           implement\n\
         session_id:      header-session\n\
         actual_model:    model-x\n",
        &[observation_with_identity(json!({}))],
    );

    capture_logged(directory.path(), "attempt-log", &log);

    let (store, latest, evidence) = latest_evidence(directory.path());
    let identity = &evidence.observations[0].observation.identity;
    assert_eq!(identity.run_id.as_deref(), Some(RUN));
    assert_eq!(identity.plan_id.as_deref(), Some(PLAN));
    assert_eq!(identity.attempt_id.as_deref(), Some("attempt-log"));
    assert_eq!(identity.task_id.as_deref(), Some("task-a"));
    assert_eq!(identity.phase.as_deref(), Some("implement"));
    assert_eq!(identity.session_id.as_deref(), Some("header-session"));
    let models = &evidence.observations[0].observation.models;
    assert_eq!(models.configured.as_deref(), Some("model-x"));
    assert_eq!(
        models.observed, None,
        "the header never sets the observed model"
    );

    let reconciled = store
        .rebuild_reconciliation(RUN, &latest)
        .expect("evidence rebuilds the snapshot");
    assert!(!reconciled.contributions.is_empty());
    let task = Allocation::Task(TaskKey {
        plan_id: Some(PLAN.to_owned()),
        task_id: "task-a".to_owned(),
    });
    assert!(
        reconciled
            .contributions
            .iter()
            .all(|row| row.allocation == task),
        "every row is allocated to the plan and task, with no no_task row"
    );
}

#[test]
fn logged_attempt_keeps_provider_identity_and_defaults_a_missing_phase() {
    let directory = TempDir::new().expect("temp dir");
    let log = write_log(
        &directory.path().join("attempt.log"),
        "task_id:         task-a\n\
         session_id:      none\n",
        &[observation_with_identity(json!({
            "session_id": "provider-session",
            "task_id": "provider-task"
        }))],
    );

    capture_logged(directory.path(), "attempt-log", &log);

    let (_store, _latest, evidence) = latest_evidence(directory.path());
    let identity = &evidence.observations[0].observation.identity;
    assert_eq!(identity.session_id.as_deref(), Some("provider-session"));
    assert_eq!(identity.task_id.as_deref(), Some("provider-task"));
    assert_eq!(
        identity.phase.as_deref(),
        Some("dispatch"),
        "a missing header phase reads as the dispatch phase"
    );
    assert_eq!(
        evidence.observations[0].observation.models.configured, None,
        "a missing actual_model stays null"
    );
}

#[test]
fn logged_attempt_header_value_of_none_leaves_field_null() {
    let directory = TempDir::new().expect("temp dir");
    let log = write_log(
        &directory.path().join("attempt.log"),
        "task_id:         none\n\
         phase:           none\n\
         session_id:      none\n\
         actual_model:    none\n",
        &[observation_with_identity(json!({}))],
    );

    capture_logged(directory.path(), "attempt-log", &log);

    let (_store, _latest, evidence) = latest_evidence(directory.path());
    let identity = &evidence.observations[0].observation.identity;
    assert_eq!(identity.run_id.as_deref(), Some(RUN));
    assert_eq!(identity.plan_id.as_deref(), Some(PLAN));
    assert_eq!(identity.attempt_id.as_deref(), Some("attempt-log"));
    assert_eq!(identity.task_id, None, "header task_id: none stays null");
    assert_eq!(
        identity.phase.as_deref(),
        Some("dispatch"),
        "header phase: none reads as the dispatch phase"
    );
    assert_eq!(
        identity.session_id, None,
        "header session_id: none stays null"
    );
    assert_eq!(
        evidence.observations[0].observation.models.configured, None,
        "header actual_model: none stays null"
    );
    assert_eq!(
        evidence.observations[0].observation.models.observed, None,
        "observed model stays null"
    );
}

#[test]
fn logged_attempt_with_a_malformed_usage_block_records_malformed_and_publishes_no_snapshot() {
    let directory = TempDir::new().expect("temp dir");
    let log = directory.path().join("broken.log");
    fs::write(
        &log,
        "GAL-DISPATCH-LOG v1\nusage_extension:  v1\nusage_collection: complete\n\
         usage_observations: serialization failed: boom\n---STDOUT---\n",
    )
    .expect("log writes");

    capture_logged(directory.path(), "broken", &log);

    let store = UsageStore::open(directory.path()).expect("store reopens");
    let listed = usage_capture::record_ids::<UsageSnapshot>(&store, RUN);
    assert!(listed.expect("list works").is_empty());
    let missing = store.read::<SnapshotEvidence>(RUN, "snap-none");
    assert!(matches!(missing, Err(StoreError::NotFound(_))));
    let records = attempt_usage_records(directory.path());
    assert_eq!(records.len(), 1);
    let content = &records[0].content;
    assert_eq!(content["completeness"], "malformed");
    let reasons = content["reasons"].as_array().expect("reasons list");
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|text| text.starts_with("usage observations malformed:"))),
        "{reasons:?}"
    );
}
