use super::*;
use crate::commands::run_state::criterion_membership::{
    FrozenCriterionMapping, FrozenCriterionMembership,
};

const CRITERION: &str = "retained-product";

fn binding() -> pipeline::report::CriterionBinding {
    pipeline::report::CriterionBinding {
        criterion_id: CRITERION.into(),
        spec_sha256: "1".repeat(64),
        membership_sha256: "2".repeat(64),
        artifact_set_sha256: "3".repeat(64),
        artifact_snapshot_sha256: "4".repeat(64),
    }
}

fn capture(task: &str, tp_id: &str) -> PhaseEvidenceCapture {
    PhaseEvidenceCapture {
        run_id: "run".into(),
        task: task.into(),
        phase: "test".into(),
        attempt: "attempt".into(),
        prompt_sha256: "5".repeat(64),
        head_sha: "6".repeat(40),
        membership: Some(FrozenCriterionMembership {
            bindings: vec![binding()],
            mappings: vec![FrozenCriterionMapping {
                tp_id: tp_id.into(),
                criterion_id: CRITERION.into(),
                task_id: task.into(),
                gate_id: CRITERION.into(),
                source_kind: Some(pipeline::report::CriterionSource::Test),
            }],
        }),
        snapshots: Default::default(),
        workdir_observation_store: None,
    }
}

fn gates(tp_id: &str, binding_sha256: &str) -> Value {
    json!({"gates": [{
        "gate_id": CRITERION,
        "criterion_results": [{
            "tp_id": tp_id, "criterion_id": CRITERION, "outcome": "pass",
            "binding_sha256": binding_sha256,
            "evidence": ["results/retained-product/result.json"],
        }],
    }]})
}

fn validate(binding_sha256: &str) -> Result<(), String> {
    let task = format!("T-{:02}", 1);
    let tp_id = format!("TP-{:02}", 1);
    let capture = capture(&task, &tp_id);
    let membership = capture.membership.clone().unwrap();
    capture.validate_criterion_rows(&gates(&tp_id, binding_sha256), &membership)
}

/// A criterion result row that cites the frozen binding digest passes, so the refusal below
/// differs from it only in that digest.
#[test]
fn a_criterion_row_with_the_frozen_binding_digest_is_accepted() {
    let accepted = digest(&serde_json::to_vec(&serde_json::to_value(binding()).unwrap()).unwrap());
    assert_eq!(validate(&accepted), Ok(()));
}

#[test]
fn a_criterion_row_with_a_wrong_binding_digest_is_refused() {
    assert_eq!(
        validate(&"0".repeat(64)),
        Err("criterion binding digest mismatch".to_owned())
    );
}

/// A TEST version 2 receipt, as the receipt validation reads it, with one criterion row that
/// cites `binding_sha256`.
fn test_receipt(binding_sha256: &str) -> (String, Value) {
    let task = format!("T-{:02}", 1);
    let tp_id = format!("TP-{:02}", 1);
    let capture = capture(&task, &tp_id);
    let mut gates = gates(&tp_id, binding_sha256);
    let gate = &mut gates["gates"][0];
    gate["premise_id"] = json!("retained");
    gate["premise_text"] = json!("The product file is retained.");
    gate["outcome"] = json!("pass");
    gate["findings"] = json!([]);
    let value = json!({
        "schema_version": 2, "task_id": task, "repair_round": 0, "attempt_id": capture.attempt,
        "implement_fix_attempt_id": null, "prompt_sha256": capture.prompt_sha256,
        "head_sha": capture.head_sha, "producer": "TESTER", "executor_terminal_state": "completed",
        "security_gate": "pass", "requires_out_of_allowlist_fix": false, "gates": gates["gates"],
    });
    (format!("Pipeline Evidence: {value}\n"), value)
}

fn validate_receipt(binding_sha256: &str) -> Result<(), String> {
    let task = format!("T-{:02}", 1);
    let tp_id = format!("TP-{:02}", 1);
    let (raw, value) = test_receipt(binding_sha256);
    capture(&task, &tp_id)
        .validate_criteria(&value, &raw)
        .map_err(|rejection| rejection.to_string())
}

/// The caller of the criterion row validation accepts a receipt whose row cites the frozen digest
/// and refuses one whose digest differs, so removing the call fails the second assertion.
#[test]
fn a_test_receipt_is_refused_for_a_wrong_criterion_binding_digest() {
    let accepted = digest(&serde_json::to_vec(&serde_json::to_value(binding()).unwrap()).unwrap());
    assert_eq!(validate_receipt(&accepted), Ok(()));
    assert_eq!(
        validate_receipt(&"0".repeat(64)),
        Err("criterion binding digest mismatch".to_owned())
    );
}
