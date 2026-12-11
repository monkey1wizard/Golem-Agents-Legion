use super::*;
use crate::commands::run_state::criterion_membership::{
    criterion_outcome, FrozenCriterionMembership,
};

pub(crate) fn criterion_observations(repo: &Path, prompt: &Path, task: Option<&str>) -> String {
    let read = || -> Result<Value, String> {
        use pipeline::report::{ArtifactValidity, CriterionMapping, CriterionRow, CriterionStatus};
        let pin_path = repo.join(pipeline::support::receipt_path::resolve_receipt_path(
            Some(prompt),
            None,
            "preflight.receipt.md",
        )?);
        let pin = match fs::read_to_string(pin_path) {
            Ok(pin) => pin,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
            Err(e) => return Err(e.to_string()),
        };
        let run = pin
            .lines()
            .find_map(|line| line.strip_prefix("run_id: "))
            .ok_or("criterion run missing")?;
        let common =
            pipeline::support::git_dir::git_common_dir_in(repo).map_err(|e| e.to_string())?;
        let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let mut records = Vec::new();
        let mut cursor = None;
        loop {
            let page = store
                .list_page(run, cursor.as_deref(), 256)
                .map_err(|e| e.to_string())?;
            for entry in page.entries {
                records.push(
                    store
                        .read(run, &entry.record_id)
                        .map_err(|e| e.to_string())?,
                );
            }
            cursor = page.next_after;
            if cursor.is_none() {
                break;
            }
        }
        let mut memberships = std::collections::BTreeMap::new();
        let mut bindings = std::collections::BTreeMap::new();
        for record in records
            .iter()
            .filter(|record| record.source_kind == "criterion-membership")
        {
            let membership = FrozenCriterionMembership::parse(&record.content)?;
            for binding in &membership.bindings {
                let key = (
                    binding.criterion_id.clone(),
                    digest_bytes(
                        &serde_json::to_vec(
                            &serde_json::to_value(binding).map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?,
                    ),
                );
                let expected = membership
                    .mappings
                    .iter()
                    .filter(|row| {
                        row.criterion_id == binding.criterion_id
                            && task.is_none_or(|task| row.task_id == task)
                    })
                    .map(|row| CriterionMapping {
                        task_id: row.task_id.clone(),
                        tp_id: row.tp_id.clone(),
                        gate_id: row.gate_id.clone(),
                    })
                    .collect::<std::collections::BTreeSet<_>>();
                bindings.insert(key.clone(), binding.clone());
                memberships
                    .entry(key)
                    .or_insert_with(std::collections::BTreeSet::new)
                    .extend(expected);
            }
        }
        if memberships.is_empty() {
            return Ok(Value::Null);
        }
        let orders = records
            .iter()
            .map(|record| {
                let sequence = criterion_operation_sequence(&common, record);
                let order = sequence.and_then(|sequence| {
                    let ordinal = if record.source_kind == "phase" || record.source_kind == "test" {
                        Some(0)
                    } else {
                        record.content["result_sequence"].as_u64()
                    }?;
                    Some((sequence, ordinal))
                });
                (record.event_id.clone(), order)
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        records.sort_by_key(|record| orders[&record.event_id]);
        let mut results = std::collections::BTreeMap::new();
        let mut result_orders = std::collections::BTreeMap::new();
        let mut ambiguous_orders = std::collections::BTreeSet::new();
        let mut observations = Vec::new();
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
                let Some(source) = row["source_kind"].as_str().or(if phase {
                    Some("test")
                } else {
                    Some(record.source_kind.as_str())
                }) else {
                    continue;
                };
                if !matches!(
                    source,
                    "test" | "orchestrator-check" | "goal-verification" | "owner-acceptance"
                ) {
                    continue;
                }
                let (Some(criterion), Some(binding), Some(task_id), Some(tp), Some(gate)) = (
                    row["criterion_id"].as_str(),
                    row["binding_sha256"].as_str(),
                    row["task_id"].as_str(),
                    row["tp_id"].as_str(),
                    row["gate_id"].as_str(),
                ) else {
                    continue;
                };
                if task.is_some_and(|task| task != task_id) {
                    continue;
                }
                let key = (criterion.to_owned(), binding.to_owned());
                let mapping = CriterionMapping {
                    task_id: task_id.into(),
                    tp_id: tp.into(),
                    gate_id: gate.into(),
                };
                if !memberships
                    .get(&key)
                    .is_some_and(|expected| expected.contains(&mapping))
                {
                    continue;
                }
                let mut status = match row["outcome"].as_str() {
                    Some("accepted") if source != "owner-acceptance" => CriterionStatus::Unverified,
                    outcome => criterion_outcome(outcome),
                };
                let marker = format!(
                    "superseded-{}",
                    digest_bytes(format!("{}:{criterion}:{binding}", record.event_id).as_bytes())
                );
                let sticky = records.iter().any(|record| {
                    record.event_id == marker && record.source_kind == "criterion-validity"
                });
                let mut validity =
                    serde_json::from_value::<ArtifactValidity>(row["artifact_validity"].clone())
                        .ok();
                let artifact_status = if let Some(validity) = validity.as_mut() {
                    let paths = validity.snapshot.entries.keys().cloned().collect();
                    let binding = &bindings[&key];
                    if validity.snapshot.digest() != binding.artifact_snapshot_sha256
                        || digest_bytes(&serde_json::to_vec(&paths).map_err(|e| e.to_string())?)
                            != binding.artifact_set_sha256
                    {
                        status = CriterionStatus::Unverified;
                    }
                    let raw =
                        serde_json::from_value::<Vec<u8>>(record.content["raw_bytes"].clone())
                            .map_err(|e| e.to_string())?;
                    match pipeline::report::artifact_snapshot(repo, &paths) {
                        Ok(current) => validity.check(&current, &raw).map_err(str::to_owned)?,
                        Err(_) => CriterionStatus::Superseded,
                    }
                } else {
                    CriterionStatus::Unverified
                };
                let target_status = criterion_result_validity(&common, repo, prompt, record, row);
                if sticky
                    || artifact_status == CriterionStatus::Superseded
                    || target_status == CriterionStatus::Superseded
                {
                    status = CriterionStatus::Superseded;
                    if !sticky {
                        let content = json!({"source_event_id":record.event_id,"criterion_id":criterion,"binding_sha256":binding,"status":"superseded"});
                        store
                            .publish(&pipeline::report::EvidenceRecord {
                                schema_version: 1,
                                event_id: marker,
                                operation_id: record.operation_id.clone(),
                                run_id: run.into(),
                                plan_generation: record.plan_generation.clone(),
                                task_id: record.task_id.clone(),
                                attempt_id: record.attempt_id.clone(),
                                parent_attempt_id: None,
                                phase: "criterion-observation".into(),
                                source_kind: "criterion-validity".into(),
                                source_version: "1".into(),
                                recorded_at_unix_ms: 0,
                                content_hash: digest_bytes(
                                    &serde_json::to_vec(&content).map_err(|e| e.to_string())?,
                                ),
                                content,
                            })
                            .map_err(|e| e.to_string())?;
                    }
                } else if artifact_status != CriterionStatus::Pass
                    || target_status != CriterionStatus::Pass
                    || row["evidence"].as_array().is_none_or(|items| {
                        items.is_empty()
                            || items
                                .iter()
                                .any(|item| item.as_str().is_none_or(|text| text.trim().is_empty()))
                    })
                {
                    status = CriterionStatus::Unverified;
                }
                let order = orders[&record.event_id];
                let order_key = (key.clone(), mapping.clone());
                if let Some(previous) = result_orders.insert(order_key.clone(), order) {
                    if order.is_none() || previous.is_none() {
                        ambiguous_orders.insert(order_key.clone());
                    }
                    if order.is_none() || previous.is_none() || order == previous {
                        status = CriterionStatus::Unverified;
                    }
                }
                if ambiguous_orders.contains(&order_key) {
                    status = CriterionStatus::Unverified;
                }
                observations.push(json!({"event_id":record.event_id,"task_id":task_id,"tp_id":tp,"criterion_id":criterion,"source_kind":source,"status":status}));
                results
                    .entry(key)
                    .or_insert_with(std::collections::BTreeMap::new)
                    .insert(mapping, status);
            }
        }
        let aggregates = memberships
            .into_iter()
            .map(|((criterion, binding), expected)| {
                let rows = results
                    .get(&(criterion.clone(), binding.clone()))
                    .into_iter()
                    .flat_map(|rows| rows.iter())
                    .map(|(mapping, status)| CriterionRow {
                        mapping: mapping.clone(),
                        status: *status,
                    })
                    .collect::<Vec<_>>();
                let status = pipeline::report::criterion_status(&expected, &rows);
                json!({"criterion_id":criterion,"binding_sha256":binding,"status":status})
            })
            .collect::<Vec<_>>();
        Ok(json!({"criteria":aggregates,"observations":observations}))
    };
    match read() {
        Ok(Value::Null) => String::new(),
        Ok(value) => format!("\nCriterion Evidence: {value}\n"),
        Err(error) => format!(
            "\nCriterion Evidence: {}\n",
            json!({"status":"unverified","reason":error})
        ),
    }
}
