use super::*;

pub(crate) fn criterion_result_input(bytes: &[u8]) -> Result<Value, CaptureError> {
    let input = correction_json(bytes)?;
    let mut required = vec![
        "schema_version",
        "run_id",
        "prompt_path",
        "task_id",
        "tp_id",
        "gate_id",
        "source_kind",
        "binding",
        "outcome",
        "evidence_refs",
        "source_operation_id",
        "source_evidence_sha256",
        "observed_head_sha",
        "goal_spec_sha256",
        "owner_acceptance_id",
        "owner_target_sha256",
    ];
    if input.get("target_reason").is_some() {
        required.push("target_reason");
        correction_text(&input["target_reason"], "target_reason")?;
    }
    let inline_output = input.get("source_output").is_some();
    if inline_output {
        // The command publishes the evidence, so the caller names none.
        if input.get("evidence_refs").is_some() || input.get("source_evidence_sha256").is_some() {
            return Err(CaptureError(
                "source_output cannot be combined with evidence_refs or source_evidence_sha256"
                    .into(),
            ));
        }
        required.retain(|key| !matches!(*key, "evidence_refs" | "source_evidence_sha256"));
        required.push("source_output");
    }
    correction_fields(&input, &required)?;
    if input["schema_version"] != 1 {
        return Err(CaptureError(
            "criterion result schema_version must be 1".into(),
        ));
    }
    for key in [
        "run_id",
        "task_id",
        "tp_id",
        "gate_id",
        "source_operation_id",
    ] {
        correction_store_id(&input[key])?;
    }
    correction_text(&input["prompt_path"], "prompt_path")?;
    let binding: pipeline::report::CriterionBinding =
        serde_json::from_value(input["binding"].clone())
            .map_err(|error| CaptureError(error.to_string()))?;
    correction_store_id(&json!(binding.criterion_id))?;
    for hash in [
        &binding.spec_sha256,
        &binding.membership_sha256,
        &binding.artifact_set_sha256,
        &binding.artifact_snapshot_sha256,
    ] {
        correction_digest(&json!(hash))?;
    }
    let source = correction_text(&input["source_kind"], "source_kind")?;
    let valid = match source {
        "orchestrator-check" | "goal-verification" => matches!(
            input["outcome"].as_str(),
            Some("pass" | "fail" | "not-run" | "unverified" | "unknown")
        ),
        "owner-acceptance" => matches!(
            input["outcome"].as_str(),
            Some("accepted" | "waived" | "pending")
        ),
        _ => false,
    };
    if !valid {
        return Err(CaptureError("invalid non-TEST source or outcome".into()));
    }
    if inline_output {
        if source != "orchestrator-check" {
            return Err(CaptureError(
                "source_output is only allowed for orchestrator-check".into(),
            ));
        }
        criterion_source_output(&input)?;
    } else {
        correction_digest(&input["source_evidence_sha256"])?;
    }
    let head = correction_text(&input["observed_head_sha"], "observed_head_sha")?;
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CaptureError("invalid observed_head_sha".into()));
    }
    for key in ["goal_spec_sha256", "owner_target_sha256"] {
        if !input[key].is_null() {
            correction_digest(&input[key])?;
        }
    }
    if source == "owner-acceptance" {
        correction_text(&input["owner_acceptance_id"], "owner_acceptance_id")?;
        if !input["goal_spec_sha256"].is_null() {
            return Err(CaptureError(
                "owner result has an inapplicable goal digest".into(),
            ));
        }
    } else if !input["owner_acceptance_id"].is_null() || !input["owner_target_sha256"].is_null() {
        return Err(CaptureError("non-owner result has owner fields".into()));
    }
    if source == "orchestrator-check" && !input["goal_spec_sha256"].is_null() {
        return Err(CaptureError(
            "orchestrator check has an inapplicable goal digest".into(),
        ));
    }
    if ((source == "goal-verification" && input["goal_spec_sha256"].is_null())
        || (source == "owner-acceptance" && input["owner_target_sha256"].is_null()))
        && input.get("target_reason").is_none()
    {
        return Err(CaptureError(
            "unobservable target requires target_reason".into(),
        ));
    }
    if !inline_output {
        correction_refs(&input["evidence_refs"])?;
    }
    Ok(input)
}

/// The closed `source_output` object of an orchestrator check: a non-empty `command`, an
/// `output` string that may be empty, and a `result` that equals `outcome`.
fn criterion_source_output(input: &Value) -> Result<(), CaptureError> {
    let output = &input["source_output"];
    correction_fields(output, &["command", "output", "result"])?;
    if correction_text(&output["command"], "source_output.command")?.is_empty() {
        return Err(CaptureError(
            "source_output.command must not be empty".into(),
        ));
    }
    if !output["output"].is_string() {
        return Err(CaptureError("source_output.output must be a string".into()));
    }
    let result = correction_text(&output["result"], "source_output.result")?;
    if !matches!(
        result,
        "pass" | "fail" | "not-run" | "unverified" | "unknown"
    ) {
        return Err(CaptureError(
            "source_output.result must be pass, fail, not-run, unverified or unknown".into(),
        ));
    }
    if output["result"] != input["outcome"] {
        return Err(CaptureError(
            "source_output.result must equal outcome".into(),
        ));
    }
    Ok(())
}

/// Publish the evidence record of a `source_output` and name it in the input, in place of
/// `evidence_refs` and `source_evidence_sha256`. The record id is
/// `source-{operation}-{first 16 hex of the sha256 of the JSON object
/// {"operation_id","recorded_at_unix_ms","content"}}`, so a retry after a later failed write
/// publishes a new record under a new id and never conflicts with the earlier one.
fn publish_source_output(
    store: &EvidenceStore,
    run: &str,
    operation: &str,
    input: &mut Value,
) -> Result<(), CaptureError> {
    let Some(content) = input
        .as_object_mut()
        .and_then(|map| map.remove("source_output"))
    else {
        return Ok(());
    };
    let mut record = event(
        run,
        operation,
        "",
        "verification",
        "command-output",
        content,
    );
    let digest = digest_bytes(
        &serde_json::to_vec(&json!({
            "operation_id": record.operation_id,
            "recorded_at_unix_ms": record.recorded_at_unix_ms,
            "content": record.content,
        }))
        .map_err(|error| CaptureError(error.to_string()))?,
    );
    let id = format!("source-{operation}-{}", &digest[..16]);
    correction_store_id(&json!(id))?;
    record.event_id = id.clone();
    let hash = pipeline::usage::store::record_digest(&record)?;
    store.publish(&record)?;
    input["evidence_refs"] = json!([{"evidence_id": id, "sha256": hash}]);
    input["source_evidence_sha256"] = json!(hash);
    Ok(())
}

pub(super) fn criterion_section(text: &str, heading: &str) -> Option<String> {
    let mut lines = text.lines().skip_while(|line| line.trim() != heading);
    lines.next()?;
    Some(
        lines
            .take_while(|line| !line.starts_with("## "))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned(),
    )
}

pub(super) fn criterion_owner_evidence(
    text: &str,
    owner_id: &str,
) -> Option<BTreeMap<String, String>> {
    let section = text.split_once("#### Owner Acceptance Evidence")?.1;
    let mut table = section
        .lines()
        .take_while(|line| !line.starts_with('#'))
        .filter(|line| line.trim().starts_with('|'));
    let headers = pipeline::receipt::split_md_row(table.next()?);
    let id_column = headers.iter().position(|cell| cell == "ID")?;
    let mut rows = table
        .map(pipeline::receipt::split_md_row)
        .filter(|cells| cells.get(id_column).is_some_and(|id| id == owner_id));
    let row = rows.next()?;
    if rows.next().is_some() || headers.len() != row.len() {
        return None;
    }
    Some(headers.into_iter().zip(row).collect())
}

pub(crate) fn criterion_target_digest(
    repo: &Path,
    prompt: &Path,
    source: &str,
    criterion: &str,
    owner_id: Option<&str>,
) -> Option<String> {
    let text = fs::read_to_string(prompt).ok()?;
    let contract = pipeline::receipt::test_plan_table::parse_criterion_contract(&text).ok()??;
    let payload = contract.criteria.get(criterion)?;
    match source {
        "goal-verification" => {
            let source_path = prompt.with_file_name(
                prompt
                    .file_name()?
                    .to_str()?
                    .strip_suffix(".prompt.md")?
                    .to_owned()
                    + ".md",
            );
            let source_text = fs::read_to_string(source_path).ok()?;
            let goal = criterion_section(&source_text, "## Goal")?;
            let success = criterion_section(&source_text, "## Success Criteria")?;
            let goals = contract
                .criteria
                .iter()
                .filter(|(_, payload)| {
                    payload.declaration.source_kind
                        == pipeline::report::CriterionSource::GoalVerification
                })
                .map(|(id, payload)| Some((id.clone(), payload.spec_sha256().ok()?)))
                .collect::<Option<BTreeMap<_, _>>>()?;
            Some(digest_bytes(
                &serde_json::to_vec(
                    &json!({"goal":goal,"success_criteria":success,"criteria":goals}),
                )
                .ok()?,
            ))
        }
        "owner-acceptance" => {
            let owner_id = owner_id?;
            if payload.declaration.target.as_deref() != Some(owner_id) {
                return None;
            }
            let owner_section = criterion_section(&text, "## Owner Acceptance")?;
            let mut table = owner_section
                .lines()
                .filter(|line| line.trim().starts_with('|'));
            let headers = pipeline::receipt::split_md_row(table.next()?);
            let id_column = headers.iter().position(|cell| cell == "ID")?;
            let rows = table
                .map(pipeline::receipt::split_md_row)
                .filter(|cells| cells.get(id_column).is_some_and(|id| id == owner_id))
                .collect::<Vec<_>>();
            if rows.len() != 1 {
                return None;
            }
            let fields = ["What to check", "Expected result", "Pass/fail rule"]
                .into_iter()
                .map(|name| {
                    Some((
                        name,
                        rows[0]
                            .get(headers.iter().position(|cell| cell == name)?)?
                            .clone(),
                    ))
                })
                .collect::<Option<BTreeMap<_, _>>>()?;
            let evidence = criterion_owner_evidence(&text, owner_id)?;
            let target = evidence.get("Target binding")?;
            if target.trim().is_empty() {
                return None;
            }
            let files = contract.files(&text).ok()?;
            let paths = payload
                .mappings
                .iter()
                .flat_map(|mapping| files[&mapping.task_id].iter().cloned())
                .collect();
            let snapshot = pipeline::report::artifact_snapshot(repo, &paths).ok()?;
            Some(digest_bytes(&serde_json::to_vec(&json!({"fields":fields,"target":target,"artifact_snapshot_sha256":snapshot.digest()})).ok()?))
        }
        _ => None,
    }
}

pub(crate) fn criterion_operation_sequence(common: &Path, record: &EvidenceRecord) -> Option<u64> {
    let store = EvidenceStore::open(common).ok()?;
    let operation = record.content["source_operation_id"]
        .as_str()
        .unwrap_or(&record.operation_id);
    let begin = store
        .read(&entry_id(operation).ok()?, operation)
        .ok()
        .or_else(|| {
            entries(&store, &record.run_id)
                .ok()?
                .into_iter()
                .find(|candidate| {
                    candidate.source_kind == "operation-begin"
                        && candidate.operation_id == operation
                })
        })?;
    (begin.source_kind == "operation-begin").then_some(())?;
    begin.content["sequence"]
        .as_u64()
        .filter(|sequence| *sequence > 0)
}

pub(crate) fn criterion_result_validity(
    common: &Path,
    repo: &Path,
    prompt: &Path,
    record: &EvidenceRecord,
    row: &Value,
) -> pipeline::report::CriterionStatus {
    use pipeline::report::CriterionStatus;
    let source = row["source_kind"].as_str().unwrap_or(&record.source_kind);
    if source == "test" {
        return CriterionStatus::Pass;
    }
    let input = &record.content;
    if input["source_kind"].as_str() != Some(source) || record.source_kind != source {
        return CriterionStatus::Unverified;
    }
    if input["status"] == "superseded" {
        return CriterionStatus::Superseded;
    }
    let Some(binding) =
        serde_json::from_value::<pipeline::report::CriterionBinding>(input["binding"].clone()).ok()
    else {
        return CriterionStatus::Unverified;
    };
    let Some(text) = fs::read_to_string(prompt).ok() else {
        return CriterionStatus::Unverified;
    };
    let Some(contract) = pipeline::receipt::test_plan_table::parse_criterion_contract(&text)
        .ok()
        .flatten()
    else {
        return CriterionStatus::Unverified;
    };
    let Some(payload) = contract.criteria.get(&binding.criterion_id) else {
        return CriterionStatus::Superseded;
    };
    let Ok(files) = contract.files(&text) else {
        return CriterionStatus::Unverified;
    };
    let paths: BTreeSet<_> = payload
        .mappings
        .iter()
        .flat_map(|mapping| files[&mapping.task_id].iter().cloned())
        .collect();
    if payload.spec_sha256().ok().as_deref() != Some(&binding.spec_sha256)
        || serde_json::to_vec(&paths)
            .ok()
            .map(|bytes| digest_bytes(&bytes))
            .as_deref()
            != Some(&binding.artifact_set_sha256)
    {
        return CriterionStatus::Superseded;
    }
    let Some(sequence) = criterion_operation_sequence(common, record) else {
        return CriterionStatus::Unverified;
    };
    if input["operation_sequence"].as_u64() != Some(sequence) {
        return CriterionStatus::Unverified;
    }
    let Some(references) = input["evidence_refs"]
        .as_array()
        .filter(|refs| !refs.is_empty())
    else {
        return CriterionStatus::Unverified;
    };
    let Ok(store) = EvidenceStore::open(common) else {
        return CriterionStatus::Unverified;
    };
    let mut source_found = false;
    for reference in references {
        let Some(id) = reference["evidence_id"].as_str() else {
            return CriterionStatus::Unverified;
        };
        let Ok(evidence) = store.read(&record.run_id, id) else {
            return CriterionStatus::Unverified;
        };
        let Ok(hash) = pipeline::usage::store::record_digest(&evidence) else {
            return CriterionStatus::Unverified;
        };
        if reference["sha256"].as_str() != Some(&hash) {
            return CriterionStatus::Unverified;
        }
        source_found |= input["source_evidence_sha256"].as_str() == Some(&hash)
            && evidence.operation_id == record.operation_id;
    }
    if !source_found {
        return CriterionStatus::Unverified;
    }
    if source == "owner-acceptance" && row["outcome"] == "accepted" {
        let evidence = input["owner_acceptance_id"]
            .as_str()
            .and_then(|id| criterion_owner_evidence(&text, id));
        if evidence.as_ref().is_none_or(|row| {
            row.get("Outcome").map(String::as_str) != Some("accepted")
                || row
                    .get("Owner evidence")
                    .is_none_or(|text| text.trim().is_empty())
        }) {
            return CriterionStatus::Unverified;
        }
    }
    let field = match source {
        "goal-verification" => "goal_spec_sha256",
        "owner-acceptance" => "owner_target_sha256",
        "orchestrator-check" => return CriterionStatus::Pass,
        _ => return CriterionStatus::Unverified,
    };
    let Some(expected) = input[field].as_str() else {
        return CriterionStatus::Unverified;
    };
    match criterion_target_digest(
        repo,
        prompt,
        source,
        row["criterion_id"].as_str().unwrap_or_default(),
        input["owner_acceptance_id"].as_str(),
    ) {
        Some(current) if current == expected => CriterionStatus::Pass,
        Some(_) => CriterionStatus::Superseded,
        None => CriterionStatus::Unverified,
    }
}

pub(crate) fn register_criterion_result(
    common: &Path,
    repo: &Path,
    mut input: Value,
) -> Result<Value, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let _lock = lock(common)?;
    let prompt = repo
        .join(input["prompt_path"].as_str().unwrap_or_default())
        .canonicalize()?;
    if !prompt.starts_with(repo.canonicalize()?) {
        return Err(CaptureError(
            "criterion prompt is outside the worktree".into(),
        ));
    }
    let run = correction_text(&input["run_id"], "run_id")?.to_owned();
    let run = run.as_str();
    let receipt = repo.join(
        pipeline::support::receipt_path::resolve_receipt_path(
            Some(&prompt),
            None,
            "preflight.receipt.md",
        )
        .map_err(CaptureError)?,
    );
    if resolve_run(common, &receipt) != RunAssociation::Bound(run.to_owned()) {
        return Err(CaptureError("criterion run binding mismatch".into()));
    }
    let scope =
        crate::commands::run_state::plan_input::resolve_scope(&prompt).map_err(CaptureError)?;
    refuse_closed_worktree(common, repo, Some(&scope), Some(run))?;
    let task = correction_text(&input["task_id"], "task_id")?.to_owned();
    let task = task.as_str();
    let membership = crate::commands::run_state::criterion_membership::load_criterion_membership(
        repo, &prompt, task,
    )
    .map_err(CaptureError)?
    .ok_or_else(|| CaptureError("missing frozen criterion membership".into()))?;
    let binding: pipeline::report::CriterionBinding =
        serde_json::from_value(input["binding"].clone())
            .map_err(|error| CaptureError(error.to_string()))?;
    if !membership.bindings.contains(&binding) {
        return Err(CaptureError("criterion binding mismatch".into()));
    }
    let source = correction_text(&input["source_kind"], "source_kind")?.to_owned();
    let source = source.as_str();
    let text = fs::read_to_string(&prompt)?;
    let contract = pipeline::receipt::test_plan_table::parse_criterion_contract(&text)
        .map_err(CaptureError)?
        .ok_or_else(|| CaptureError("missing criterion declarations".into()))?;
    let payload = contract
        .criteria
        .get(&binding.criterion_id)
        .ok_or_else(|| CaptureError("unknown criterion".into()))?;
    if serde_json::to_value(&payload.declaration.source_kind)
        .map_err(|error| CaptureError(error.to_string()))?
        != input["source_kind"]
        || payload
            .spec_sha256()
            .map_err(|error| CaptureError(error.to_string()))?
            != binding.spec_sha256
        || !payload.mappings.iter().any(|row| {
            row.task_id == task && input["tp_id"] == row.tp_id && input["gate_id"] == row.gate_id
        })
        || (source == "owner-acceptance"
            && input["owner_acceptance_id"].as_str() != payload.declaration.target.as_deref())
        || (source == "orchestrator-check"
            && payload
                .test_plans
                .iter()
                .any(|row| !matches!(row.test_type.as_str(), "grep" | "manual" | "documentation")))
    {
        return Err(CaptureError("criterion source or mapping mismatch".into()));
    }
    if !membership.mappings.iter().any(|row| {
        row.criterion_id == binding.criterion_id
            && row.task_id == task
            && input["tp_id"] == row.tp_id
            && input["gate_id"] == row.gate_id
            && row
                .source_kind
                .as_ref()
                .is_none_or(|kind| *kind == payload.declaration.source_kind)
    }) {
        return Err(CaptureError("frozen criterion mapping mismatch".into()));
    }
    let files = contract.files(&text).map_err(CaptureError)?;
    let paths: BTreeSet<_> = payload
        .mappings
        .iter()
        .flat_map(|row| files[&row.task_id].iter().cloned())
        .collect();
    let snapshot = pipeline::report::artifact_snapshot(repo, &paths)?;
    if digest_bytes(&serde_json::to_vec(&paths).map_err(|error| CaptureError(error.to_string()))?)
        != binding.artifact_set_sha256
        || snapshot.digest() != binding.artifact_snapshot_sha256
    {
        return Err(CaptureError("criterion artifact binding mismatch".into()));
    }
    let operation =
        correction_text(&input["source_operation_id"], "source_operation_id")?.to_owned();
    let operation = operation.as_str();
    let probe = event(run, operation, "probe", source, source, input.clone());
    let sequence = criterion_operation_sequence(common, &probe)
        .ok_or_else(|| CaptureError("source operation sequence unavailable".into()))?;
    let records = entries(&store, run)?;
    let result_sequence = records
        .iter()
        .filter(|record| record.operation_id == operation)
        .filter_map(|record| record.content["result_sequence"].as_u64())
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| CaptureError("criterion sequence exhausted".into()))?;
    publish_source_output(&store, run, operation, &mut input)?;
    let mut raw = Vec::new();
    let mut source_found = false;
    for reference in correction_refs(&input["evidence_refs"])? {
        let id = correction_text(&reference["evidence_id"], "evidence_id")?;
        let evidence = store.read(run, id)?;
        let hash = pipeline::usage::store::record_digest(&evidence)?;
        if reference["sha256"] != hash {
            return Err(CaptureError("criterion evidence integrity-failure".into()));
        }
        source_found |=
            input["source_evidence_sha256"] == hash && evidence.operation_id == operation;
        raw.extend(serde_json::to_vec(&evidence).map_err(|error| CaptureError(error.to_string()))?);
    }
    if !source_found {
        return Err(CaptureError(
            "source evidence is not bound to the source operation".into(),
        ));
    }
    let binding_hash = digest_bytes(
        &serde_json::to_vec(&input["binding"]).map_err(|error| CaptureError(error.to_string()))?,
    );
    let mut content = input.clone();
    content["operation_sequence"] = json!(sequence);
    content["result_sequence"] = json!(result_sequence);
    let row = json!({"task_id":task,"tp_id":input["tp_id"],"gate_id":input["gate_id"],
        "criterion_id":binding.criterion_id,"source_kind":source,"outcome":input["outcome"],
        "binding_sha256":binding_hash,"evidence":input["evidence_refs"].as_array().into_iter().flatten()
            .filter_map(|reference| reference["evidence_id"].as_str()).collect::<Vec<_>>(),
        "artifact_validity":pipeline::report::ArtifactValidity::new(snapshot, &raw)});
    let id = format!("criterion-{operation}-{result_sequence}");
    let probe = event(run, operation, &id, source, source, content.clone());
    let validity = criterion_result_validity(common, repo, &prompt, &probe, &row);
    let status = if (source == "goal-verification" && input["goal_spec_sha256"].is_null())
        || (source == "owner-acceptance" && input["owner_target_sha256"].is_null())
    {
        "unknown"
    } else {
        match validity {
            pipeline::report::CriterionStatus::Pass => match input["outcome"].as_str() {
                Some("pass" | "accepted") => "pass",
                Some("fail") => "fail",
                _ => "unverified",
            },
            pipeline::report::CriterionStatus::Superseded => "superseded",
            _ => "unknown",
        }
    };
    content["status"] = json!(status);
    content["raw_bytes"] = json!(raw);
    content["criterion_results"] = json!([row]);
    let mut record = event(run, operation, &id, source, source, content);
    record.task_id = Some(task.into());
    let mut frozen = event(
        run,
        operation,
        &format!("membership-{operation}-{result_sequence}"),
        source,
        "criterion-membership",
        membership.value(),
    );
    frozen.task_id = Some(task.into());
    store.publish(&frozen)?;
    store.publish(&record)?;
    Ok(
        json!({"record_id":id,"operation_id":operation,"operation_sequence":sequence,"result_sequence":result_sequence,"status":status}),
    )
}

pub(crate) fn register_correction(
    common: &Path,
    worktree: &Path,
    input: Value,
) -> Result<Value, CaptureError> {
    let register = fs::read(worktree.join(".dev/mistake-register.md"))?;
    if digest_bytes(&register) != input["register_sha256"].as_str().unwrap_or_default() {
        return Err(CaptureError("register digest mismatch".into()));
    }
    let register_text = String::from_utf8(register).map_err(|e| CaptureError(e.to_string()))?;
    let id = format!(
        "correction-{}-r{}",
        input["correction_id"].as_str().unwrap_or_default(),
        input["revision"]
    );
    let operation = begin(
        common,
        BeginInput {
            phase: "correction".into(),
            invocation_id: id.clone(),
            run_id: None,
            worktree: worktree.to_path_buf(),
            host: "gal".into(),
            host_session: None,
            owner_pid: Some(std::process::id()),
            plan_scope: None,
        },
    )?
    .operation_id;
    let store = EvidenceStore::open(common)?;
    let result = (|| -> Result<Value, CaptureError> {
        let _lock = lock(common)?;
        let mut records = correction_records(common, &store)?;
        for reference in correction_refs(&input["rule"]["evidence_refs"])?
            .iter()
            .chain(correction_refs(&input["verification"]["evidence_refs"])?)
        {
            let evidence_id = correction_text(&reference["evidence_id"], "evidence_id")?;
            let expected = correction_digest(&reference["sha256"])?;
            let path = worktree.join(evidence_id);
            let digest = if path.is_file() {
                digest_bytes(&fs::read(path)?)
            } else {
                let matches: Vec<_> = records
                    .iter()
                    .filter(|record| record.event_id == evidence_id)
                    .collect();
                if matches.is_empty() {
                    return Err(CaptureError(format!(
                        "unreadable evidence reference `{evidence_id}`"
                    )));
                }
                let mut digests = BTreeSet::new();
                for record in matches {
                    digests.insert(record_digest(record)?);
                }
                if digests.len() != 1 {
                    return Err(CaptureError(format!(
                        "ambiguous evidence reference `{evidence_id}`"
                    )));
                }
                digests
                    .into_iter()
                    .next()
                    .ok_or_else(|| CaptureError("missing evidence digest".into()))?
            };
            if digest != expected {
                return Err(CaptureError(format!(
                    "evidence reference digest mismatch `{evidence_id}`"
                )));
            }
        }
        let mut content = input.clone();
        content["run_id"] = Value::Null;
        content["task_id"] = Value::Null;
        content["register_snapshot"] = json!({"path":".dev/mistake-register.md", "sha256":input["register_sha256"], "text":register_text});
        let existing: Vec<_> = records
            .iter()
            .filter(|record| record.event_id == id)
            .collect();
        if existing
            .iter()
            .any(|record| record.source_kind != "correction" || record.content != content)
        {
            return Err(CaptureError(format!("correction conflict for `{id}`")));
        }
        let (correction, publish) = if let Some(record) = existing
            .into_iter()
            .min_by_key(|record| (record.recorded_at_unix_ms, &record.run_id))
        {
            (record.clone(), false)
        } else {
            let scope = entry_id(&operation)?;
            let record = event(&scope, &operation, &id, "correction", "correction", content);
            records.push(record.clone());
            (record, true)
        };
        let associations = correction_associations(&correction, records)?;
        if publish {
            store.publish(&correction)?;
        }
        Ok(
            json!({"correction_id":input["correction_id"],"revision":input["revision"],"record_id":id,
            "operation_id":correction.operation_id,"run_id":null,"task_id":null,"association":associations}),
        )
    })();
    end(common, &operation, "completed", None, None)?;
    result
}
