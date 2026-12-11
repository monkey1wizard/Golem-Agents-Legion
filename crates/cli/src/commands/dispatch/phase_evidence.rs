use super::*;
use crate::commands::run_state::criterion_membership::criterion_outcome;
use dispatch::dispatch::{TerminalState, WorktreeObservation, WorktreeObservationStatus};
use pipeline::task_spec::{
    PIPELINE_CRITERION_RESULT_KEYS, PIPELINE_EVIDENCE_KEYS, PIPELINE_FINDING_KEYS,
    PIPELINE_GATE_KEYS,
};
use pipeline::usage::digest_bytes as digest;
use serde_json::{json, Value};
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

/// Read the explicit safety verdict from the phase's appended evidence line.
/// Free-form prose is deliberately never interpreted as a safety decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::commands) struct PipelineSafety {
    pub(in crate::commands) security_failed: bool,
    pub(in crate::commands) requires_out_of_allowlist_fix: bool,
    pub(in crate::commands) high_or_critical_finding_open: bool,
}

/// Kind of a rejected `Pipeline Evidence` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::commands) enum EvidenceRejection {
    /// The line count, JSON shape, key set or a field value is wrong.
    Format,
    /// `executor_terminal_state` names a redispatchable executor failure.
    Executor,
    /// `executor_terminal_state` is `workdir-escape` or `workdir-changed`.
    Unclassified,
}

/// Parse the phase's `Pipeline Evidence` line. The check order is the line
/// count, the JSON object and its key set, then `executor_terminal_state`,
/// then every other field.
pub(in crate::commands) fn structured_security_gate(
    result: &str,
    phase: &str,
    task: &str,
) -> Result<PipelineSafety, EvidenceRejection> {
    use EvidenceRejection::Format;
    let mut evidence = result
        .lines()
        .filter_map(|line| line.strip_prefix("Pipeline Evidence:"));
    let raw = evidence.next().ok_or(Format)?.trim();
    if evidence.next().is_some() {
        return Err(Format);
    }
    let value: serde_json::Value = serde_json::from_str(raw).map_err(|_| Format)?;
    let object = value.as_object().ok_or(Format)?;
    let keys = PIPELINE_EVIDENCE_KEYS;
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err(Format);
    }
    let text = |key: &str| {
        object
            .get(key)
            .and_then(|value| value.as_str())
            .ok_or(Format)
    };
    match text("executor_terminal_state")? {
        "completed" => {}
        state if pipeline::phase_failure::REDISPATCHABLE_TERMINAL_STATES.contains(&state) => {
            return Err(EvidenceRejection::Executor);
        }
        "workdir-escape" | "workdir-changed" => return Err(EvidenceRejection::Unclassified),
        _ => return Err(Format),
    }
    let version = object
        .get("schema_version")
        .and_then(|value| value.as_u64())
        .ok_or(Format)?;
    let producer = text("producer")?;
    let task_id = text("task_id")?;
    let gates = object.get("gates").ok_or(Format)?;
    let out_of_allowlist = object
        .get("requires_out_of_allowlist_fix")
        .and_then(|value| value.as_bool())
        .ok_or(Format)?;
    if !matches!((phase, version), (_, 1) | ("test", 2))
        || task_id.is_empty()
        || !task_id.eq_ignore_ascii_case(task)
        || text("attempt_id")?.is_empty()
        || !matches!(producer.to_ascii_uppercase().as_str(), "TESTER" | "AUDITOR")
        || !producer.eq_ignore_ascii_case(if phase == "audit" {
            "AUDITOR"
        } else {
            "TESTER"
        })
        || !valid_evidence_hash(text("prompt_sha256")?, 64)
        || !valid_evidence_hash(text("head_sha")?, 40)
        || !valid_pipeline_gates_version(gates, version)
    {
        return Err(Format);
    }
    let round = object
        .get("repair_round")
        .and_then(|value| value.as_u64())
        .ok_or(Format)?;
    let fix_attempt = object.get("implement_fix_attempt_id").ok_or(Format)?;
    if (round == 0 && !fix_attempt.is_null())
        || (round > 0 && fix_attempt.as_str().is_none_or(str::is_empty))
    {
        return Err(Format);
    }
    let security_failed = match text("security_gate")? {
        "fail" => true,
        "pass" => false,
        _ => return Err(Format),
    };
    Ok(PipelineSafety {
        security_failed,
        requires_out_of_allowlist_fix: out_of_allowlist,
        high_or_critical_finding_open: pipeline_has_open_high_or_critical(gates),
    })
}

pub(in crate::commands) fn valid_evidence_hash(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Why a phase evidence observation refused a receipt, with its failure kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::commands) struct PhaseEvidenceRejection {
    pub(in crate::commands) kind: pipeline::phase_failure::PhaseFailure,
    message: String,
}

impl PhaseEvidenceRejection {
    fn new(kind: pipeline::phase_failure::PhaseFailure, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PhaseEvidenceRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// An evidence store or snapshot error is not a triage failure.
impl From<String> for PhaseEvidenceRejection {
    fn from(message: String) -> Self {
        Self::new(pipeline::phase_failure::PhaseFailure::Unclassified, message)
    }
}

impl From<&str> for PhaseEvidenceRejection {
    fn from(message: &str) -> Self {
        Self::new(pipeline::phase_failure::PhaseFailure::Unclassified, message)
    }
}

impl From<PhaseEvidenceRejection> for String {
    fn from(rejection: PhaseEvidenceRejection) -> Self {
        rejection.message
    }
}

pub(crate) struct PhaseEvidenceCapture {
    pub(in crate::commands) run_id: String,
    pub(in crate::commands) task: String,
    pub(in crate::commands) phase: String,
    pub(in crate::commands) attempt: String,
    pub(in crate::commands) prompt_sha256: String,
    pub(in crate::commands) head_sha: String,
    pub(in crate::commands) membership:
        Option<crate::commands::run_state::criterion_membership::FrozenCriterionMembership>,
    pub(in crate::commands) snapshots:
        std::collections::BTreeMap<String, pipeline::report::ArtifactSnapshot>,
    pub(in crate::commands) workdir_observation_store: Option<pipeline::report::EvidenceStore>,
}

pub(in crate::commands) struct WorkdirObservationSample<'a> {
    pub(in crate::commands) terminal_state: Option<&'a TerminalState>,
    pub(in crate::commands) worktree: Option<&'a WorktreeObservation>,
    pub(in crate::commands) recorded_at_unix_ms: u64,
}

pub(in crate::commands) const WORKDIR_OBSERVATION_VERSION: u32 = 1;

/// The union of the canonical Files sets of the tasks one criterion covers.
/// A task whose Files field cannot be parsed refuses the whole set.
pub(crate) fn criterion_artifact_paths<'a>(
    prompt: &str,
    tasks: impl Iterator<Item = &'a str>,
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut paths = std::collections::BTreeSet::new();
    for task in tasks {
        paths.extend(pipeline::receipt::test_plan_table::criterion_task_files(
            prompt, task,
        )?);
    }
    Ok(paths)
}

impl PhaseEvidenceCapture {
    pub(crate) fn prepare(
        repo: &Path,
        prompt: &Path,
        task: &str,
        phase: &str,
        attempt: &str,
        expect_workdir_observation: bool,
    ) -> Result<Option<Self>, String> {
        if !matches!(phase, "test" | "audit") {
            return Ok(None);
        }
        let pin_path = repo.join(pipeline::support::receipt_path::resolve_receipt_path(
            Some(prompt),
            None,
            "preflight.receipt.md",
        )?);
        let run_id = match fs::read_to_string(pin_path) {
            Ok(pin) => pin
                .lines()
                .find_map(|line| line.strip_prefix("run_id: "))
                .filter(|id| !id.is_empty())
                .ok_or("phase run identity missing")?
                .to_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if pipeline::support::git_dir::git_common_dir_in(repo).is_err() {
                    return Ok(None);
                }
                format!("standalone-{attempt}")
            }
            Err(e) => return Err(e.to_string()),
        };
        let text = fs::read_to_string(prompt).map_err(|e| e.to_string())?;
        let membership =
            crate::commands::run_state::criterion_membership::load_criterion_membership(
                repo, prompt, task,
            )?;
        let mut snapshots = std::collections::BTreeMap::new();
        if let Some(membership) = &membership {
            for binding in &membership.bindings {
                let paths = criterion_artifact_paths(
                    &text,
                    membership
                        .mappings
                        .iter()
                        .filter(|row| row.criterion_id == binding.criterion_id)
                        .map(|row| row.task_id.as_str()),
                )?;
                if paths.is_empty()
                    || digest(&serde_json::to_vec(&paths).map_err(|e| e.to_string())?)
                        != binding.artifact_set_sha256
                {
                    return Err("criterion artifact set does not match frozen binding".into());
                }
                snapshots.insert(
                    binding.criterion_id.clone(),
                    pipeline::report::artifact_snapshot(repo, &paths).map_err(|e| e.to_string())?,
                );
            }
        }
        let common =
            pipeline::support::git_dir::git_common_dir_in(repo).map_err(|e| e.to_string())?;
        let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let capture = Self {
            run_id,
            task: task.to_owned(),
            phase: phase.to_owned(),
            attempt: attempt.to_owned(),
            prompt_sha256: digest(text.as_bytes()),
            head_sha: crate::commands::dispatch::host_head(repo)?,
            membership,
            snapshots,
            workdir_observation_store: expect_workdir_observation.then(|| store.clone()),
        };
        let mut content = json!({"run_id":capture.run_id,"task":capture.task,"phase":capture.phase,"attempt":capture.attempt,
            "prompt_sha256":capture.prompt_sha256,"head_sha":capture.head_sha,
            "membership":capture.membership.as_ref().map(|membership|membership.value()),"snapshots":capture.snapshots});
        if expect_workdir_observation {
            content["expected_workdir_observation_version"] = json!(WORKDIR_OBSERVATION_VERSION);
            content["evidence_refs"] = json!([{
                "scope": capture.run_id,
                "event_id": capture.workdir_observation_event_id(),
            }]);
        }
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: format!("phase-binding-{attempt}"),
                operation_id: attempt.into(),
                run_id: capture.run_id.clone(),
                plan_generation: Some(capture.prompt_sha256.clone()),
                task_id: Some(task.into()),
                attempt_id: Some(attempt.into()),
                parent_attempt_id: None,
                phase: phase.into(),
                source_kind: "phase-binding".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 0,
                content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
                content,
            })
            .map_err(|e| e.to_string())?;
        Ok(Some(capture))
    }

    fn workdir_observation_event_id(&self) -> String {
        format!("workdir-observation-{}", self.attempt)
    }

    pub(in crate::commands) fn observe_workdir(
        &self,
        outcome: &dispatch::run::DispatchOutcome,
    ) -> Result<(), String> {
        if let Some(store) = &self.workdir_observation_store {
            let sample = WorkdirObservationSample {
                terminal_state: outcome.terminal_state.as_ref(),
                worktree: outcome.evidence.worktree_observation(),
                recorded_at_unix_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
            };
            self.publish_workdir_observation(store, &sample)?;
        }
        Ok(())
    }

    pub(in crate::commands) fn publish_workdir_observation(
        &self,
        store: &pipeline::report::EvidenceStore,
        sample: &WorkdirObservationSample<'_>,
    ) -> Result<pipeline::usage::Publication, String> {
        let worktree = sample.worktree;
        let status = match worktree.map(|observation| &observation.status) {
            Some(WorktreeObservationStatus::ObservedChange) => "observed-change",
            Some(WorktreeObservationStatus::Unchanged) => "unchanged",
            Some(WorktreeObservationStatus::Unavailable) => "unavailable",
            None => "unsampled",
        };
        let content = json!({
            "native_terminal_state": sample.terminal_state.map(TerminalState::as_str),
            "status": status,
            "sampled_before": worktree.map(|observation| &observation.sampled_before),
            "sampled_after": worktree.map(|observation| &observation.sampled_after),
            "before_paths_sha256": worktree.and_then(|observation| observation.before_paths_sha256.as_deref()),
            "after_paths_sha256": worktree.and_then(|observation| observation.after_paths_sha256.as_deref()),
            "changed_paths": worktree.and_then(|observation| observation.changed_paths.as_deref()),
        });
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: self.workdir_observation_event_id(),
                operation_id: self.attempt.clone(),
                run_id: self.run_id.clone(),
                plan_generation: Some(self.prompt_sha256.clone()),
                task_id: Some(self.task.clone()),
                attempt_id: Some(self.attempt.clone()),
                parent_attempt_id: None,
                phase: self.phase.clone(),
                source_kind: "workdir-observation".into(),
                source_version: WORKDIR_OBSERVATION_VERSION.to_string(),
                recorded_at_unix_ms: sample.recorded_at_unix_ms,
                content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
                content,
            })
            .map_err(|e| e.to_string())
    }

    pub(in crate::commands) fn observe(
        &self,
        repo: &Path,
        raw: &[u8],
    ) -> Result<(), PhaseEvidenceRejection> {
        use pipeline::report::{ArtifactValidity, CriterionMapping, CriterionRow, CriterionStatus};
        let text = String::from_utf8_lossy(raw);
        let lines = text
            .lines()
            .filter_map(|line| line.strip_prefix("Pipeline Evidence:"))
            .collect::<Vec<_>>();
        let parsed = (lines.len() == 1)
            .then(|| serde_json::from_str::<Value>(lines[0]).ok())
            .flatten();
        let version = parsed
            .as_ref()
            .and_then(|value| value["schema_version"].as_u64());
        let validation = if version == Some(2) {
            self.validate_criteria(parsed.as_ref().unwrap(), &text)
        } else {
            Ok(())
        };
        let mut rows = Vec::new();
        let mut aggregates = serde_json::Map::new();
        if let Some(membership) = &self.membership {
            for binding in &membership.bindings {
                let expected = membership
                    .mappings
                    .iter()
                    .filter(|row| row.criterion_id == binding.criterion_id)
                    .map(|row| CriterionMapping {
                        tp_id: row.tp_id.clone(),
                        task_id: row.task_id.clone(),
                        gate_id: row.gate_id.clone(),
                    })
                    .collect::<std::collections::BTreeSet<_>>();
                let snapshot = &self.snapshots[&binding.criterion_id];
                let current = pipeline::report::artifact_snapshot(
                    repo,
                    &snapshot.entries.keys().cloned().collect(),
                );
                let mut validity = ArtifactValidity::new(snapshot.clone(), raw);
                let valid = match current {
                    Ok(current) => validity.check(&current, raw).map_err(str::to_owned)?,
                    Err(_) => {
                        validity.superseded = true;
                        CriterionStatus::Superseded
                    }
                };
                if snapshot.digest() != binding.artifact_snapshot_sha256 {
                    validity.superseded = true;
                }
                let mut criterion_rows = Vec::new();
                if validation.is_ok() && version == Some(2) {
                    if let Some(gates) = parsed.as_ref().and_then(|value| value["gates"].as_array())
                    {
                        for gate in gates {
                            for result in gate["criterion_results"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|result| {
                                    result["criterion_id"].as_str()
                                        == Some(binding.criterion_id.as_str())
                                })
                            {
                                let status = if valid == CriterionStatus::Superseded
                                    || validity.superseded
                                {
                                    CriterionStatus::Superseded
                                } else {
                                    criterion_outcome(result["outcome"].as_str())
                                };
                                let mapping = CriterionMapping {
                                    task_id: self.task.clone(),
                                    tp_id: result["tp_id"].as_str().unwrap().to_owned(),
                                    gate_id: gate["gate_id"].as_str().unwrap().to_owned(),
                                };
                                criterion_rows.push(CriterionRow {
                                    mapping: mapping.clone(),
                                    status,
                                });
                                rows.push(json!({"task_id": mapping.task_id, "tp_id": mapping.tp_id,
                                    "criterion_id": binding.criterion_id, "gate_id": mapping.gate_id,
                                    "source_kind": "test", "outcome": result["outcome"], "status": status,
                                    "binding_sha256": result["binding_sha256"], "evidence": result["evidence"],
                                    "artifact_validity": validity}));
                            }
                        }
                    }
                }
                aggregates.insert(
                    binding.criterion_id.clone(),
                    json!(pipeline::report::criterion_status(
                        &expected,
                        &criterion_rows
                    )),
                );
            }
        }
        let fields = phase_fields(parsed.as_ref());
        let missing = PIPELINE_EVIDENCE_KEYS
            .iter()
            .filter(|key| !fields.contains_key(**key))
            .copied()
            .collect::<Vec<_>>();
        let content = json!({"raw_content": text, "raw_bytes": raw, "pipeline_evidence": parsed,
            "fields": fields, "missing_fields": missing, "criterion_results": rows, "criterion_status": aggregates,
            "validation_error": validation.as_ref().err().map(ToString::to_string),
            "test_verdict": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Verdict")),
            "red_proof": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Red-proof base failure")),
            "independence": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Verification Independence")),
            "timing": text.lines().find_map(|line| pipeline::task_spec::receipt_field(line, "Timing"))});
        let common =
            pipeline::support::git_dir::git_common_dir_in(repo).map_err(|e| e.to_string())?;
        let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let event_id = format!("phase-{}", self.attempt);
        match store.read(&self.run_id, &event_id) {
            Ok(previous) if previous.content["raw_bytes"] == content["raw_bytes"] => {
                return validation;
            }
            Ok(_) => return Err("phase evidence conflicts with retained attempt".into()),
            Err(pipeline::usage::StoreError::NotFound(_)) => {}
            Err(e) => return Err(e.to_string().into()),
        }
        let record = pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id,
            operation_id: self.attempt.clone(),
            run_id: self.run_id.clone(),
            plan_generation: Some(self.prompt_sha256.clone()),
            task_id: Some(self.task.clone()),
            attempt_id: Some(self.attempt.clone()),
            parent_attempt_id: None,
            phase: self.phase.clone(),
            source_kind: "phase".into(),
            source_version: version
                .map(|v| v.to_string())
                .unwrap_or_else(|| "missing".into()),
            recorded_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
            content,
        };
        store.publish(&record).map_err(|e| e.to_string())?;
        validation
    }

    pub(in crate::commands) fn validate_criteria(
        &self,
        value: &Value,
        raw: &str,
    ) -> Result<(), PhaseEvidenceRejection> {
        if self.phase != "test" || structured_security_gate(raw, "test", &self.task).is_err() {
            return Err(PhaseEvidenceRejection::new(
                pipeline::phase_failure::PhaseFailure::Format,
                "invalid TEST version 2 Pipeline Evidence",
            ));
        }
        if value["attempt_id"].as_str() != Some(&self.attempt)
            || value["prompt_sha256"].as_str() != Some(&self.prompt_sha256)
            || value["head_sha"].as_str() != Some(&self.head_sha)
        {
            return Err(PhaseEvidenceRejection::new(
                pipeline::phase_failure::PhaseFailure::Executor,
                "criterion receipt dispatch binding mismatch",
            ));
        }
        let membership = self
            .membership
            .as_ref()
            .filter(|m| !m.bindings.is_empty())
            .ok_or_else(|| {
                PhaseEvidenceRejection::new(
                    pipeline::phase_failure::PhaseFailure::Unclassified,
                    "TEST version 2 has no frozen criterion binding",
                )
            })?;
        self.validate_criterion_rows(value, membership)
            .map_err(|message| {
                PhaseEvidenceRejection::new(pipeline::phase_failure::PhaseFailure::Format, message)
            })
    }

    /// Check each criterion result row of a TEST version 2 receipt.
    fn validate_criterion_rows(
        &self,
        value: &Value,
        membership: &crate::commands::run_state::criterion_membership::FrozenCriterionMembership,
    ) -> Result<(), String> {
        let expected = membership
            .mappings
            .iter()
            .filter(|row| {
                row.task_id == self.task
                    && matches!(
                        row.source_kind,
                        None | Some(pipeline::report::CriterionSource::Test)
                    )
            })
            .map(|row| {
                (
                    (row.tp_id.as_str(), row.criterion_id.as_str()),
                    row.gate_id.as_str(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut seen = std::collections::BTreeSet::new();
        for gate in value["gates"].as_array().ok_or("gates missing")? {
            for row in gate["criterion_results"]
                .as_array()
                .ok_or("criterion_results missing")?
            {
                let object = row.as_object().ok_or("criterion result is not an object")?;
                if object.len() != PIPELINE_CRITERION_RESULT_KEYS.len()
                    || PIPELINE_CRITERION_RESULT_KEYS
                        .iter()
                        .any(|key| !object.contains_key(*key))
                {
                    return Err("criterion result keys mismatch".into());
                }
                let tp = row["tp_id"].as_str().ok_or("tp_id missing")?;
                let criterion = row["criterion_id"].as_str().ok_or("criterion_id missing")?;
                if expected.get(&(tp, criterion)).copied() != gate["gate_id"].as_str()
                    || !seen.insert((tp, criterion))
                {
                    return Err("unknown or duplicate criterion combination".into());
                }
                let binding = membership
                    .bindings
                    .iter()
                    .find(|binding| binding.criterion_id == criterion)
                    .ok_or("criterion binding missing")?;
                let binding_digest = digest(
                    &serde_json::to_vec(&serde_json::to_value(binding).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?,
                );
                if row["binding_sha256"].as_str() != Some(&binding_digest) {
                    return Err("criterion binding digest mismatch".into());
                }
                if !matches!(
                    row["outcome"].as_str(),
                    Some("pass" | "fail" | "not-run" | "unverified")
                ) || row["evidence"].as_array().is_none_or(|items| {
                    items.is_empty()
                        || items
                            .iter()
                            .any(|item| item.as_str().is_none_or(|text| text.trim().is_empty()))
                }) {
                    return Err("invalid criterion outcome or evidence".into());
                }
            }
        }
        if seen.len() != expected.len() {
            return Err("missing criterion combination".into());
        }
        Ok(())
    }
}

pub(in crate::commands) fn phase_fields(value: Option<&Value>) -> serde_json::Map<String, Value> {
    PIPELINE_EVIDENCE_KEYS
        .iter()
        .filter_map(|key| {
            let value = value?.get(*key)?;
            let valid = match *key {
                "schema_version" | "repair_round" => value.as_u64().is_some(),
                "requires_out_of_allowlist_fix" => value.is_boolean(),
                "implement_fix_attempt_id" => {
                    value.is_null() || value.as_str().is_some_and(|text| !text.is_empty())
                }
                "gates" => value.is_array(),
                "prompt_sha256" => value
                    .as_str()
                    .is_some_and(|text| valid_evidence_hash(text, 64)),
                "head_sha" => value
                    .as_str()
                    .is_some_and(|text| valid_evidence_hash(text, 40)),
                "security_gate" => matches!(value.as_str(), Some("pass" | "fail")),
                _ => value.as_str().is_some_and(|text| !text.trim().is_empty()),
            };
            valid.then(|| ((*key).into(), value.clone()))
        })
        .collect()
}

pub(in crate::commands) fn observe_host_phase(
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    raw: &[u8],
) -> Result<(), PhaseEvidenceRejection> {
    if !matches!(manifest.phase.as_str(), "test" | "audit") {
        return Ok(());
    }
    let common = match pipeline::support::git_dir::git_common_dir_in(&manifest.worktree) {
        Ok(common) => common,
        Err(_) => return Ok(()),
    };
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    let record = match store.read(
        &manifest.run_id,
        &format!("phase-binding-{}", manifest.attempt_id),
    ) {
        Ok(record) => record,
        Err(pipeline::usage::StoreError::NotFound(_)) => return Ok(()),
        Err(e) => return Err(e.to_string().into()),
    };
    let content = record.content;
    let text = |key: &str| {
        content[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("phase binding {key} missing"))
    };
    let capture = PhaseEvidenceCapture {
        run_id: text("run_id")?,
        task: text("task")?,
        phase: text("phase")?,
        attempt: text("attempt")?,
        prompt_sha256: text("prompt_sha256")?,
        head_sha: text("head_sha")?,
        membership: if content["membership"].is_null() {
            None
        } else {
            Some(
                crate::commands::run_state::criterion_membership::FrozenCriterionMembership::parse(
                    &content["membership"],
                )?,
            )
        },
        snapshots: serde_json::from_value(content["snapshots"].clone())
            .map_err(|e| e.to_string())?,
        workdir_observation_store: None,
    };
    capture.observe(&manifest.worktree, raw)
}

pub(in crate::commands) fn valid_pipeline_gates_version(
    value: &serde_json::Value,
    version: u64,
) -> bool {
    let Some(gates) = value.as_array() else {
        return false;
    };
    if gates.is_empty() {
        return false;
    }
    let mut gate_ids = std::collections::BTreeSet::new();
    let mut finding_ids = std::collections::BTreeSet::new();
    for gate in gates {
        let Some(gate) = gate.as_object() else {
            return false;
        };
        let keys = PIPELINE_GATE_KEYS;
        if gate.len() != keys.len() + usize::from(version == 2)
            || keys.iter().any(|key| !gate.contains_key(*key))
            || (version == 2
                && gate
                    .get("criterion_results")
                    .and_then(Value::as_array)
                    .is_none())
            || gate
                .get("gate_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
            || gate
                .get("premise_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
            || gate
                .get("premise_text")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
            || !matches!(
                gate.get("outcome").and_then(serde_json::Value::as_str),
                Some("pass" | "fail")
            )
            || !gate_ids.insert(
                gate.get("gate_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap()
                    .to_string(),
            )
        {
            return false;
        }
        let Some(findings) = gate.get("findings").and_then(serde_json::Value::as_array) else {
            return false;
        };
        for finding in findings {
            let Some(finding) = finding.as_object() else {
                return false;
            };
            let keys = PIPELINE_FINDING_KEYS;
            if finding.len() != keys.len()
                || keys.iter().any(|key| !finding.contains_key(*key))
                || finding
                    .get("finding_id")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(str::is_empty)
                || !matches!(
                    finding.get("severity").and_then(serde_json::Value::as_str),
                    Some("critical" | "high" | "medium" | "low")
                )
                || !matches!(
                    finding.get("origin").and_then(serde_json::Value::as_str),
                    Some("initial" | "fix-regression" | "missing-contract" | "pre-existing")
                )
                || !matches!(
                    finding
                        .get("resolution")
                        .and_then(serde_json::Value::as_str),
                    Some("open" | "fixed" | "dismissed")
                )
                || !finding_ids.insert(
                    finding
                        .get("finding_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap()
                        .to_string(),
                )
                || finding
                    .get("evidence")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(|items| {
                        items.is_empty()
                            || items
                                .iter()
                                .any(|item| item.as_str().is_none_or(str::is_empty))
                    })
            {
                return false;
            }
        }
    }
    true
}

pub(in crate::commands) fn pipeline_has_open_high_or_critical(value: &serde_json::Value) -> bool {
    value.as_array().is_some_and(|gates| {
        gates.iter().any(|gate| {
            gate.get("findings")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|findings| {
                    findings.iter().any(|finding| {
                        matches!(
                            finding.get("severity").and_then(serde_json::Value::as_str),
                            Some("high" | "critical")
                        ) && finding
                            .get("resolution")
                            .and_then(serde_json::Value::as_str)
                            == Some("open")
                    })
                })
        })
    })
}

#[cfg(test)]
mod tests;
