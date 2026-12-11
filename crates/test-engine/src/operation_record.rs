//! The records of one operation: its claim, started, result and terminal files, and the checks
//! that decide whether a recorded attempt can be reused or recovered.

use pipeline::support::receipt_path::{resolve_receipt_path, validate_task_component};
use std::path::{Path, PathBuf};

pub fn operation_sha256(bytes: &[u8]) -> String {
    pipeline::usage::digest_bytes(bytes)
}

pub fn operation_key(binding: &serde_json::Value) -> Result<String, String> {
    parse_operation_binding(&serde_json::to_vec(binding).map_err(|e| e.to_string())?)?;
    let mut canonical = binding.clone();
    canonical.sort_all_objects();
    Ok(operation_sha256(
        &serde_json::to_vec(&canonical).map_err(|e| e.to_string())?,
    ))
}

pub fn operation_fields(value: &serde_json::Value, fields: &[&str]) -> Result<(), String> {
    let object = value.as_object().ok_or("expected object")?;
    if object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)) {
        return Err("unexpected or missing operation field".into());
    }
    Ok(())
}

pub fn operation_parse_json(raw: &[u8]) -> Result<serde_json::Value, String> {
    let value: serde_json::Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let mut in_string = false;
    let mut escaped = false;
    let mut keys = 0;
    for byte in raw {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
        } else if *byte == b'"' {
            in_string = true;
        } else if *byte == b':' {
            keys += 1;
        }
    }
    fn count_keys(value: &serde_json::Value) -> usize {
        match value {
            serde_json::Value::Object(object) => {
                object.len() + object.values().map(count_keys).sum::<usize>()
            }
            serde_json::Value::Array(array) => array.iter().map(count_keys).sum(),
            _ => 0,
        }
    }
    if keys != count_keys(&value) {
        return Err("duplicate operation field".into());
    }
    Ok(value)
}

pub fn operation_validate_binding(value: &serde_json::Value) -> Result<(), String> {
    operation_fields(
        value,
        &[
            "schema_version",
            "canonical_worktree",
            "canonical_prompt_path",
            "plan_scope",
            "run_id",
            "task_id",
            "phase",
            "commit",
            "prompt_sha256",
            "execution_binding_sha256",
            "baseline_sha256",
            "authority",
        ],
    )?;
    if value["schema_version"] != 1 {
        return Err("wrong operation schema version".into());
    }
    for field in [
        "canonical_worktree",
        "canonical_prompt_path",
        "plan_scope",
        "run_id",
        "task_id",
        "phase",
        "commit",
        "prompt_sha256",
        "execution_binding_sha256",
        "baseline_sha256",
    ] {
        if !value[field].is_string() {
            return Err(format!("invalid {field}"));
        }
    }
    let authority = &value["authority"];
    match authority["kind"].as_str() {
        Some("regression") => {
            operation_fields(authority, &["kind", "argv", "acceptance_sha256"])?;
            if !authority["argv"]
                .as_array()
                .is_some_and(|a| a.iter().all(|v| v.is_string()))
                || !authority["acceptance_sha256"].is_string()
            {
                return Err("invalid regression authority".into());
            }
        }
        Some("fix") => {
            operation_fields(authority, &["kind", "fix_authority_sha256"])?;
            if !authority["fix_authority_sha256"].is_string() {
                return Err("invalid fix authority".into());
            }
        }
        _ => return Err("invalid operation authority".into()),
    }
    Ok(())
}

pub fn parse_operation_binding(raw: &[u8]) -> Result<serde_json::Value, String> {
    let value = operation_parse_json(raw)?;
    operation_validate_binding(&value)?;
    Ok(value)
}

pub fn operation_optional_string(value: &serde_json::Value) -> bool {
    value.is_null() || value.is_string()
}

pub fn operation_process(value: &serde_json::Value, pid: &str) -> Result<(), String> {
    operation_fields(value, &[pid, "process_birth"])?;
    if value[pid].as_u64().is_none_or(|n| n > u32::MAX as u64)
        || !operation_optional_string(&value["process_birth"])
    {
        return Err("invalid operation process".into());
    }
    Ok(())
}

pub fn operation_driver(value: &serde_json::Value) -> Result<(), String> {
    let object = value.as_object().ok_or("invalid driver attempt")?;
    let mut fields = vec![
        "attempt_id",
        "task_id",
        "phase",
        "process_id",
        "process_birth",
        "dispatch_claimed",
    ];
    if object.contains_key("route_binding") {
        fields.push("route_binding");
    }
    operation_fields(value, &fields)?;
    if ["attempt_id", "task_id", "phase"]
        .iter()
        .any(|f| !value[*f].is_string())
        || !(value["process_id"].is_null()
            || value["process_id"]
                .as_u64()
                .is_some_and(|n| n <= u32::MAX as u64))
        || !operation_optional_string(&value["process_birth"])
        || !value["dispatch_claimed"].is_boolean()
    {
        return Err("invalid driver attempt".into());
    }
    if let Some(route) = object.get("route_binding") {
        if !route.is_null() {
            operation_fields(route, &["version", "digest"])?;
            if route["version"]
                .as_u64()
                .is_none_or(|n| n > u32::MAX as u64)
                || !route["digest"].is_string()
            {
                return Err("invalid route binding".into());
            }
        }
    }
    Ok(())
}

pub fn operation_validate_record(value: &serde_json::Value, kind: &str) -> Result<(), String> {
    let mut fields = vec![
        "schema_version",
        "record_kind",
        "binding",
        "operation_key",
        "attempt_id",
        "original_lineage_id",
        "predecessor_attempt_id",
    ];
    fields.extend_from_slice(match kind {
        "claim" => &["owner", "driver_attempt", "coordinator_revision"],
        "started" => &["claim_sha256", "process"],
        "result" => &[
            "claim_sha256",
            "started_sha256",
            "outcome",
            "duration_ms",
            "stdout",
            "stderr",
        ],
        "terminal" => &[
            "claim_sha256",
            "started_sha256",
            "result_sha256",
            "driver_closure",
        ],
        _ => return Err("invalid record kind".into()),
    });
    operation_fields(value, &fields)?;
    if value["schema_version"] != 1 || value["record_kind"].as_str() != Some(kind) {
        return Err("invalid record version or kind".into());
    }
    operation_validate_binding(&value["binding"])?;
    for field in ["operation_key", "attempt_id", "original_lineage_id"] {
        if !value[field].is_string() {
            return Err(format!("invalid {field}"));
        }
    }
    if !operation_optional_string(&value["predecessor_attempt_id"]) {
        return Err("invalid predecessor".into());
    }
    if kind != "claim" && !value["claim_sha256"].is_string() {
        return Err("invalid claim hash".into());
    }
    if matches!(kind, "result" | "terminal") && !operation_optional_string(&value["started_sha256"])
    {
        return Err("invalid started hash".into());
    }
    match kind {
        "claim" => {
            operation_process(&value["owner"], "pid")?;
            if !value["driver_attempt"].is_null() {
                operation_driver(&value["driver_attempt"])?;
            }
            if !(value["coordinator_revision"].is_null()
                || value["coordinator_revision"].as_u64().is_some())
            {
                return Err("invalid revision".into());
            }
        }
        "started" => operation_process(&value["process"], "pid")?,
        "result" => {
            if value["duration_ms"].as_u64().is_none() {
                return Err("invalid duration".into());
            }
            for field in ["stdout", "stderr"] {
                let output = &value[field];
                if !output.is_null() {
                    operation_fields(output, &["path", "sha256"])?;
                    if !output["path"].is_string() || !output["sha256"].is_string() {
                        return Err("invalid output".into());
                    }
                } else if value["binding"]["authority"]["kind"] == "regression" {
                    return Err("missing regression output".into());
                }
            }
            let outcome = &value["outcome"];
            match outcome["kind"].as_str() {
                Some("not_started") => {
                    operation_fields(
                        outcome,
                        &["kind", "stage", "error", "provider_not_launched"],
                    )?;
                    if !matches!(outcome["stage"].as_str(), Some("spawn" | "pre_provider"))
                        || outcome["error"].as_str().is_none_or(str::is_empty)
                        || outcome["provider_not_launched"] != true
                    {
                        return Err("invalid not_started outcome".into());
                    }
                }
                Some("terminated") => {
                    operation_fields(outcome, &["kind", "reason", "cleanup"])?;
                    let cleanup = &outcome["cleanup"];
                    operation_fields(
                        cleanup,
                        &[
                            "owner_pid",
                            "process_birth",
                            "containment",
                            "confirmed_empty",
                        ],
                    )?;
                    if !matches!(
                        outcome["reason"].as_str(),
                        Some(
                            "start_evidence_rejected"
                                | "StartEvidence"
                                | "StartEvidenceRejected"
                                | "Deadline"
                                | "Cancelled"
                                | "Wait"
                        )
                    ) || cleanup["owner_pid"]
                        .as_u64()
                        .is_none_or(|n| n > u32::MAX as u64)
                        || !operation_optional_string(&cleanup["process_birth"])
                        || !matches!(
                            cleanup["containment"].as_str(),
                            Some("windows_job" | "unix_process_group")
                        )
                        || cleanup["confirmed_empty"] != true
                    {
                        return Err("invalid terminated outcome".into());
                    }
                }
                Some("exited") => {
                    operation_fields(outcome, &["kind", "code"])?;
                    if !outcome["code"].is_null()
                        && outcome["code"]
                            .as_i64()
                            .is_none_or(|n| i32::try_from(n).is_err())
                    {
                        return Err("invalid exit code".into());
                    }
                }
                Some("unknown") => {
                    operation_fields(outcome, &["kind", "stage", "error"])?;
                    if !outcome["stage"].is_string()
                        || outcome["error"].as_str().is_none_or(str::is_empty)
                    {
                        return Err("invalid unknown outcome".into());
                    }
                }
                _ => return Err("invalid outcome".into()),
            }
        }
        "terminal" => {
            if !value["result_sha256"].is_string() {
                return Err("invalid result hash".into());
            }
            let closure = &value["driver_closure"];
            if !closure.is_null() {
                operation_fields(
                    closure,
                    &["driver_attempt", "closed_revision", "provider_not_launched"],
                )?;
                operation_driver(&closure["driver_attempt"])?;
                if closure["closed_revision"].as_u64().is_none()
                    || !closure["provider_not_launched"].is_boolean()
                {
                    return Err("invalid driver closure".into());
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

macro_rules! operation_record_functions {
    ($build:ident, $parse:ident, $kind:literal) => {
        pub fn $build(value: &serde_json::Value) -> Result<Vec<u8>, String> {
            operation_validate_record(value, $kind)?;
            serde_json::to_vec(value).map_err(|e| e.to_string())
        }
        pub fn $parse(raw: &[u8]) -> Result<serde_json::Value, String> {
            let value = operation_parse_json(raw)?;
            operation_validate_record(&value, $kind)?;
            Ok(value)
        }
    };
}
operation_record_functions!(build_operation_claim, parse_operation_claim, "claim");
operation_record_functions!(build_operation_started, parse_operation_started, "started");
operation_record_functions!(build_operation_result, parse_operation_result, "result");
operation_record_functions!(
    build_operation_terminal,
    parse_operation_terminal,
    "terminal"
);

pub fn inspect_recovery_records(directory: &Path) -> Result<(), String> {
    let read = |name: &str| {
        std::fs::read(directory.join(name))
            .map_err(|error| format!("recovery {name} unavailable: {error}"))
    };
    let claim_bytes = read("claim.json")?;
    let claim = parse_operation_claim(&claim_bytes).map_err(|e| format!("invalid claim: {e}"))?;
    let result_bytes = read("result.json")?;
    let result =
        parse_operation_result(&result_bytes).map_err(|e| format!("invalid result: {e}"))?;
    let terminal_bytes = read("terminal.json")?;
    let terminal =
        parse_operation_terminal(&terminal_bytes).map_err(|e| format!("invalid terminal: {e}"))?;
    for record in [&result, &terminal] {
        for field in [
            "binding",
            "operation_key",
            "attempt_id",
            "original_lineage_id",
            "predecessor_attempt_id",
        ] {
            if record[field] != claim[field] {
                return Err(format!("recovery {field} mismatch"));
            }
        }
    }
    let claim_hash = operation_sha256(&claim_bytes);
    if result["claim_sha256"] != claim_hash
        || terminal["claim_sha256"] != claim_hash
        || terminal["result_sha256"] != operation_sha256(&result_bytes)
        || terminal["started_sha256"] != result["started_sha256"]
    {
        return Err("recovery record digest mismatch".into());
    }
    if let Some(hash) = result["started_sha256"].as_str() {
        let bytes = read("started.json")?;
        let started =
            parse_operation_started(&bytes).map_err(|e| format!("invalid started: {e}"))?;
        if operation_sha256(&bytes) != hash || started["claim_sha256"] != claim_hash {
            return Err("recovery started digest mismatch".into());
        }
        for field in [
            "binding",
            "operation_key",
            "attempt_id",
            "original_lineage_id",
            "predecessor_attempt_id",
        ] {
            if started[field] != claim[field] {
                return Err(format!("recovery started {field} mismatch"));
            }
        }
    } else if directory.join("started.json").exists() {
        return Err("unexpected recovery started record".into());
    }
    for name in ["stdout", "stderr"] {
        if !result[name].is_null() {
            let filename = format!("{name}.out");
            if result[name]["path"] != filename
                || result[name]["sha256"] != operation_sha256(&read(&filename)?)
            {
                return Err(format!("recovery {name} digest mismatch"));
            }
        }
    }
    Ok(())
}

pub fn verify_recovery_binding(
    directory: &Path,
    request: &pipeline::coordinator::OperationRecoveryRequest,
    driver: &Option<pipeline::coordinator::ActiveAttempt>,
) -> Result<(), String> {
    inspect_recovery_records(directory)?;
    let claim = parse_operation_claim(
        &std::fs::read(directory.join("claim.json"))
            .map_err(|e| format!("recovery claim unavailable: {e}"))?,
    )?;
    let binding = &claim["binding"];
    let operation = serde_json::to_value(request.operation).map_err(|e| e.to_string())?;
    if binding["authority"]["kind"] != operation {
        return Err("recovery operation mismatch".into());
    }
    for (field, actual, expected) in [
        (
            "operation_key",
            &claim["operation_key"],
            request.operation_key.as_str(),
        ),
        ("task_id", &binding["task_id"], request.task_id.as_str()),
        ("run_id", &binding["run_id"], request.run_id.as_str()),
        (
            "prompt_sha256",
            &binding["prompt_sha256"],
            request.prompt_sha256.as_str(),
        ),
        (
            "execution_binding_sha256",
            &binding["execution_binding_sha256"],
            request.execution_binding_sha256.as_str(),
        ),
        ("commit", &binding["commit"], request.commit.as_str()),
        (
            "predecessor_attempt_id",
            &claim["attempt_id"],
            request.predecessor_attempt_id.as_str(),
        ),
        (
            "plan_scope",
            &binding["plan_scope"],
            request.plan_scope.as_str(),
        ),
        ("phase", &binding["phase"], request.phase.as_str()),
    ] {
        if actual.as_str() != Some(expected) {
            return Err(format!("recovery {field} mismatch"));
        }
    }
    if !claim["predecessor_attempt_id"].is_null()
        || claim["original_lineage_id"] != claim["attempt_id"]
    {
        return Err("recovery original_lineage_id cannot be verified".into());
    }
    if claim["driver_attempt"] != serde_json::to_value(driver).map_err(|e| e.to_string())? {
        return Err("recovery driver_attempt mismatch".into());
    }
    Ok(())
}

pub fn classify_recovery_terminal(
    directory: &Path,
    owner_alive: bool,
) -> Result<pipeline::coordinator::RecoveryTerminalFact, String> {
    use pipeline::coordinator::RecoveryTerminalFact;
    inspect_recovery_records(directory)?;
    if owner_alive {
        return Err("recovery owner is live".into());
    }
    let result = parse_operation_result(
        &std::fs::read(directory.join("result.json"))
            .map_err(|e| format!("recovery result unavailable: {e}"))?,
    )?;
    match result["outcome"]["kind"].as_str() {
        Some("not_started") if result["started_sha256"].is_null() => {
            Ok(RecoveryTerminalFact::NotStarted)
        }
        Some("terminated")
            if result["binding"]["authority"]["kind"] == "regression"
                && result["outcome"]["reason"] == "start_evidence_rejected"
                && result["started_sha256"].is_null() =>
        {
            Ok(RecoveryTerminalFact::RegressionTerminatedAndCleaned)
        }
        _ => Err("recovery terminal outcome is not trusted".into()),
    }
}

pub fn operation_attempt_path(
    source: &Path,
    task: &str,
    key: &str,
    attempt: &str,
) -> Result<PathBuf, String> {
    validate_task_component(key)?;
    validate_task_component(attempt)?;
    Ok(
        resolve_receipt_path(Some(source), Some(task), "operations")?
            .join(key)
            .join(attempt),
    )
}

pub fn operation_create_file(directory: &Path, name: &str) -> Result<std::fs::File, String> {
    if !matches!(
        name,
        "claim.json"
            | "started.json"
            | "result.json"
            | "terminal.json"
            | "stdout.out"
            | "stderr.out"
    ) {
        return Err("invalid operation file".into());
    }
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))
        .map_err(|e| e.to_string())
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static RECOVERY_STAGE_CONTROL: std::cell::RefCell<Option<(&'static str, std::sync::mpsc::Sender<&'static str>, std::sync::mpsc::Receiver<bool>)>> = const { std::cell::RefCell::new(None) };
    pub static RECOVERY_CLAIM_WRITE_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn recovery_stage(stage: &'static str) -> Result<(), String> {
    RECOVERY_STAGE_CONTROL.with(|control| {
        let mut control = control.borrow_mut();
        if let Some((target, reached, release)) = control.as_mut() {
            reached.send(stage).map_err(|error| error.to_string())?;
            if *target == stage {
                if release.recv().map_err(|error| error.to_string())? {
                    return Err(format!("injected recovery failure at {stage}"));
                }
            }
        }
        Ok(())
    })
}

pub fn operation_validated_attempts(
    directory: &Path,
    key: &str,
    binding: &serde_json::Value,
    require_success: bool,
    predecessor: Option<&str>,
) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("operation directory: {error}")),
    };
    let mut validated = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if entry.file_name() == "lineages" || predecessor.is_some_and(|id| entry.file_name() == id)
        {
            continue;
        }
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            return Err(format!("invalid operation attempt: {}", path.display()));
        }
        let read = |name: &str| {
            std::fs::read(path.join(name))
                .map_err(|e| format!("operation {name} missing or unreadable: {e}"))
        };
        let claim_bytes = read("claim.json")?;
        let claim =
            parse_operation_claim(&claim_bytes).map_err(|e| format!("invalid claim: {e}"))?;
        let terminal_bytes =
            read("terminal.json").map_err(|e| format!("unfinished operation: {e}"))?;
        let terminal = parse_operation_terminal(&terminal_bytes)
            .map_err(|e| format!("invalid terminal: {e}"))?;
        let result_bytes = read("result.json")?;
        let result =
            parse_operation_result(&result_bytes).map_err(|e| format!("invalid result: {e}"))?;
        let attempt = entry.file_name().to_string_lossy().into_owned();
        for record in [&claim, &result, &terminal] {
            if record["binding"] != *binding
                || record["operation_key"] != key
                || record["attempt_id"] != attempt
                || record["original_lineage_id"] != claim["original_lineage_id"]
                || record["predecessor_attempt_id"] != claim["predecessor_attempt_id"]
            {
                return Err("operation binding or lineage mismatch".into());
            }
        }
        let claim_hash = operation_sha256(&claim_bytes);
        if result["claim_sha256"] != claim_hash
            || terminal["claim_sha256"] != claim_hash
            || terminal["result_sha256"] != operation_sha256(&result_bytes)
            || terminal["started_sha256"] != result["started_sha256"]
        {
            return Err("operation record digest mismatch".into());
        }
        if let Some(started_hash) = result["started_sha256"].as_str() {
            let bytes = read("started.json")?;
            let started =
                parse_operation_started(&bytes).map_err(|e| format!("invalid started: {e}"))?;
            if operation_sha256(&bytes) != started_hash
                || started["claim_sha256"] != claim_hash
                || started["binding"] != *binding
                || started["operation_key"] != key
                || started["attempt_id"] != attempt
                || started["original_lineage_id"] != claim["original_lineage_id"]
                || started["predecessor_attempt_id"] != claim["predecessor_attempt_id"]
            {
                return Err("operation started digest or lineage mismatch".into());
            }
        } else if path.join("started.json").exists() {
            return Err("unexpected operation started record".into());
        }
        for name in ["stdout", "stderr"] {
            let filename = format!("{name}.out");
            if result[name]["path"] != filename
                || result[name]["sha256"] != operation_sha256(&read(&filename)?)
            {
                return Err(format!("operation {name} output hash mismatch"));
            }
        }
        let outcome = &result["outcome"];
        if require_success && (outcome["kind"] != "exited" || outcome["code"] != 0) {
            // A failed attempt that exited with an exit code stays as history. It is checked like
            // any other, but only a passing attempt is reused, so a rerun starts a new attempt
            // beside it. Every other outcome still refuses the operation: a recovery takes over
            // a not-started or terminated attempt, an unknown outcome can leave its process
            // running, and an exit without a code comes from a signal.
            let ended = outcome["kind"] == "exited" && outcome["code"].is_i64();
            // A recovery that names this attempt as its predecessor owns the next attempt, so an
            // ordinary run beside it stops as before.
            let recovering = directory.join("lineages").join(&attempt).exists();
            if !ended || recovering {
                return Err("operation result has nonzero or unknown exit".into());
            }
            continue;
        }
        validated.push(path);
    }
    if require_success && validated.len() > 1 {
        return Err("duplicate reusable operation results".into());
    }
    Ok(validated)
}

pub fn operation_reusable(
    directory: &Path,
    key: &str,
    binding: &serde_json::Value,
) -> Result<bool, String> {
    Ok(operation_validated_attempts(directory, key, binding, true, None)?.len() == 1)
}

#[derive(Debug, Clone)]
pub struct RecoverySuccessor {
    pub operation_key: String,
    pub attempt_id: String,
    pub original_lineage_id: String,
    pub predecessor_attempt_id: String,
}
