use super::*;

#[derive(Debug, Clone, PartialEq)]
pub struct Correctness {
    pub first_pass: MetricResult,
    pub current_pass: MetricResult,
    pub validation_coverage: MetricResult,
    pub task_convergence: MetricResult,
}

impl Correctness {
    pub fn first_pass(&self) -> &MetricResult {
        &self.first_pass
    }

    pub fn current_pass(&self) -> &MetricResult {
        &self.current_pass
    }

    pub fn validation_coverage(&self) -> &MetricResult {
        &self.validation_coverage
    }

    pub fn task_convergence(&self) -> &MetricResult {
        &self.task_convergence
    }
}

pub fn correctness(input: &MetricInput, population: &str) -> Result<Correctness, FreezeError> {
    criterion_correctness(input, population, None)
}

pub(super) fn criterion_correctness(
    input: &MetricInput,
    population: &str,
    selected: Option<&BTreeSet<(String, String)>>,
) -> Result<Correctness, FreezeError> {
    use crate::report::{
        CriterionBinding, CriterionMapping, CriterionPayload, CriterionRow, CriterionStatus,
    };
    let (mut members, complete) = input.criterion_population(population)?;
    if let Some(selected) = selected {
        members.retain(|key| selected.contains(key));
    }
    let records: Vec<_> = input.population_records(population).collect();
    let mut payloads = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let mut frozen_mappings: BTreeMap<String, BTreeSet<CriterionMapping>> = BTreeMap::new();
    for record in &records {
        if record.source_kind == "criterion-manifest" {
            if let Some(criteria) = record.content["contract"]["criteria"].as_object() {
                for value in criteria.values() {
                    let payload: CriterionPayload = serde_json::from_value(value.clone())
                        .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
                    let key = (
                        payload.declaration.criterion_id.clone(),
                        payload
                            .spec_sha256()
                            .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?,
                    );
                    payloads.insert(key, payload);
                }
            }
        } else if record.source_kind == "criterion-membership" {
            let values: Vec<CriterionBinding> =
                serde_json::from_value(record.content["bindings"].clone())
                    .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?;
            for binding in values {
                let hash = crate::usage::digest_bytes(
                    &serde_json::to_vec(&binding)
                        .map_err(|_| FreezeError::Integrity(record.event_id.clone()))?,
                );
                for row in record.content["mappings"].as_array().into_iter().flatten() {
                    if row["criterion_id"].as_str() != Some(&binding.criterion_id) {
                        continue;
                    }
                    if let (Some(task), Some(tp), Some(gate)) = (
                        row["task_id"].as_str(),
                        row["tp_id"].as_str(),
                        row["gate_id"].as_str(),
                    ) {
                        frozen_mappings
                            .entry(hash.clone())
                            .or_default()
                            .insert(CriterionMapping {
                                task_id: task.into(),
                                tp_id: tp.into(),
                                gate_id: gate.into(),
                            });
                    }
                }
                bindings.insert(hash, binding);
            }
        }
    }
    let mut sequences = BTreeMap::new();
    for record in &records {
        if record.source_kind == "operation-begin" {
            if let Some(sequence) = record.content["sequence"].as_u64().filter(|n| *n > 0) {
                sequences.insert(record.operation_id.clone(), sequence);
            }
        }
    }
    type Key = ((String, String), CriterionMapping);
    type Observation = (Option<(u64, u64)>, CriterionStatus, CriterionStatus);
    let mut observations: BTreeMap<Key, Vec<Observation>> = BTreeMap::new();
    for record in &records {
        let phase = record.source_kind == "phase"
            && record.content["pipeline_evidence"]["schema_version"] == 2;
        if !phase
            && !matches!(
                record.source_kind.as_str(),
                "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
            )
        {
            continue;
        }
        for row in record.content["criterion_results"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let source = row["source_kind"].as_str().unwrap_or(if phase {
                "test"
            } else {
                &record.source_kind
            });
            if !matches!(
                source,
                "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
            ) || (!phase && source != record.source_kind)
            {
                continue;
            }
            let Some(binding_hash) = row["binding_sha256"].as_str() else {
                continue;
            };
            let Some(binding) = bindings.get(binding_hash) else {
                continue;
            };
            let key = (binding.criterion_id.clone(), binding.spec_sha256.clone());
            let Some(payload) = payloads.get(&key) else {
                continue;
            };
            if row["criterion_id"].as_str() != Some(binding.criterion_id.as_str())
                || serde_json::to_value(&payload.declaration.source_kind)
                    .ok()
                    .as_ref()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .as_deref()
                    != Some(source)
            {
                continue;
            }
            let (Some(task), Some(tp), Some(gate)) = (
                row["task_id"].as_str(),
                row["tp_id"].as_str(),
                row["gate_id"].as_str(),
            ) else {
                continue;
            };
            let mapping = CriterionMapping {
                task_id: task.into(),
                tp_id: tp.into(),
                gate_id: gate.into(),
            };
            if !payload.mappings.contains(&mapping)
                || !frozen_mappings
                    .get(binding_hash)
                    .is_some_and(|rows| rows.contains(&mapping))
            {
                continue;
            }
            let validity = serde_json::from_value::<crate::report::ArtifactValidity>(
                row["artifact_validity"].clone(),
            )
            .ok();
            let raw = serde_json::from_value::<Vec<u8>>(record.content["raw_bytes"].clone()).ok();
            let valid = validity.as_ref().zip(raw.as_ref()).is_some_and(|(v, raw)| {
                v.snapshot.digest() == binding.artifact_snapshot_sha256
                    && crate::usage::digest_bytes(raw) == v.source_evidence_sha256
                    && crate::usage::digest_bytes(
                        &serde_json::to_vec(
                            &v.snapshot.entries.keys().cloned().collect::<BTreeSet<_>>(),
                        )
                        .unwrap_or_default(),
                    ) == binding.artifact_set_sha256
            }) && row["evidence"].as_array().is_some_and(|items| {
                !items.is_empty()
                    && items
                        .iter()
                        .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
            });
            let outcome = match row["outcome"].as_str() {
                Some("pass") => CriterionStatus::Pass,
                Some("accepted") if source == "owner-acceptance" => CriterionStatus::Pass,
                Some("fail") => CriterionStatus::Fail,
                _ => CriterionStatus::Unverified,
            };
            let initial = if valid
                && (source == "test"
                    || matches!(
                        (outcome, record.content["status"].as_str()),
                        (CriterionStatus::Pass, Some("pass" | "superseded"))
                            | (CriterionStatus::Fail, Some("fail" | "superseded"))
                    )) {
                outcome
            } else {
                CriterionStatus::Unverified
            };
            let invalidated = validity.as_ref().is_some_and(|v| v.superseded)
                || record.content["status"] == "superseded"
                || records.iter().any(|r| {
                    r.source_kind == "criterion-validity"
                        && r.content["source_event_id"] == record.event_id
                        && r.content["criterion_id"] == binding.criterion_id
                        && r.content["binding_sha256"] == binding_hash
                        && r.content["status"] == "superseded"
                });
            let current = if invalidated {
                CriterionStatus::Superseded
            } else {
                initial
            };
            let order = sequences
                .get(&record.operation_id)
                .copied()
                .and_then(|seq| {
                    if phase || source == "test" {
                        Some((seq, 0))
                    } else {
                        record.content["result_sequence"].as_u64().map(|n| (seq, n))
                    }
                });
            observations
                .entry((key, mapping))
                .or_default()
                .push((order, initial, current));
        }
    }
    let mut first_pass = 0;
    let mut current_pass = 0;
    let mut validated = 0;
    let mut first_unknown = 0;
    let mut current_unknown = 0;
    let mut tasks: BTreeMap<String, CriterionStatus> = BTreeMap::new();
    for key in &members {
        let Some(payload) = payloads.get(key) else {
            first_unknown += 1;
            current_unknown += 1;
            continue;
        };
        let mut first_rows = Vec::new();
        let mut current_rows = Vec::new();
        for mapping in &payload.mappings {
            let mut entries = observations
                .get(&(key.clone(), mapping.clone()))
                .cloned()
                .unwrap_or_default();
            entries.sort_by_key(|entry| entry.0);
            let ambiguous = entries.len() > 1
                && (entries.iter().any(|entry| entry.0.is_none())
                    || entries.windows(2).any(|pair| pair[0].0 == pair[1].0));
            if let Some(first) = entries.first() {
                first_rows.push(CriterionRow {
                    mapping: mapping.clone(),
                    status: if ambiguous {
                        CriterionStatus::Unverified
                    } else {
                        first.1
                    },
                });
                current_rows.push(CriterionRow {
                    mapping: mapping.clone(),
                    status: if ambiguous {
                        CriterionStatus::Unverified
                    } else {
                        entries.last().unwrap().2
                    },
                });
            }
        }
        let first = crate::report::criterion_status(&payload.mappings, &first_rows);
        let current = crate::report::criterion_status(&payload.mappings, &current_rows);
        first_pass += u64::from(first == CriterionStatus::Pass);
        current_pass += u64::from(current == CriterionStatus::Pass);
        validated += u64::from(matches!(
            current,
            CriterionStatus::Pass | CriterionStatus::Fail
        ));
        first_unknown += u64::from(matches!(
            first,
            CriterionStatus::Unverified | CriterionStatus::Superseded
        ));
        current_unknown += u64::from(matches!(
            current,
            CriterionStatus::Unverified | CriterionStatus::Superseded
        ));
        for mapping in &payload.mappings {
            let state = tasks
                .entry(mapping.task_id.clone())
                .or_insert(CriterionStatus::Pass);
            *state = match (*state, current) {
                (CriterionStatus::Fail, _) | (_, CriterionStatus::Fail) => CriterionStatus::Fail,
                (CriterionStatus::Pass, CriterionStatus::Pass) => CriterionStatus::Pass,
                _ => CriterionStatus::Unverified,
            };
        }
    }
    for record in &records {
        if record.source_kind == "blocker"
            && !matches!(
                record.content["status"].as_str(),
                Some("resolved" | "closed")
            )
        {
            if let Some(task) = record
                .task_id
                .as_deref()
                .or_else(|| record.content["task_id"].as_str())
            {
                if let Some(converged) = tasks.get_mut(task) {
                    *converged = CriterionStatus::Fail;
                }
            }
        }
    }
    let denominator = complete.then_some(members.len() as u64);
    let mut first = input.metric_result("correctness-first-pass-v1", population, "ratio");
    first.set_ratio(first_pass, denominator, first_unknown);
    let mut current = input.metric_result("correctness-current-pass-v1", population, "ratio");
    current.set_ratio(current_pass, denominator, current_unknown);
    let mut coverage =
        input.metric_result("correctness-validation-coverage-v1", population, "ratio");
    coverage.set_ratio(validated, denominator, 0);
    let mut convergence =
        input.metric_result("correctness-task-convergence-v1", population, "tasks");
    convergence.set_ratio(
        tasks
            .values()
            .filter(|status| **status == CriterionStatus::Pass)
            .count() as u64,
        (complete && members.iter().all(|key| payloads.contains_key(key)))
            .then_some(tasks.len() as u64),
        tasks
            .values()
            .filter(|status| **status == CriterionStatus::Unverified)
            .count() as u64,
    );
    Ok(Correctness {
        first_pass: first,
        current_pass: current,
        validation_coverage: coverage,
        task_convergence: convergence,
    })
}
