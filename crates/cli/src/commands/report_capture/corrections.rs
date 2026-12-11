use super::*;

/// Writes a gate receipt and captures it for the plan scope of the gate's resolved target, never
/// for the receipt path. A capture failure is reported and never changes the write result.
pub(crate) fn write_gate_receipt<F, E>(
    gate: &str,
    mode: &str,
    path: &Path,
    text: &str,
    plan_scope: Option<&str>,
    write: F,
) -> Result<(), E>
where
    F: FnOnce() -> Result<(), E>,
    E: std::fmt::Display,
{
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let worktree = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let capture = (|| -> Result<(PathBuf, String), CaptureError> {
        let common =
            pipeline::support::git_dir::git_common_dir_in(&worktree).map_err(CaptureError)?;
        let invocation_id = format!(
            "{}-{}-{}",
            std::process::id(),
            now(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let operation = begin(
            &common,
            BeginInput {
                phase: "gate".into(),
                invocation_id,
                run_id: None,
                worktree,
                host: "gal".into(),
                host_session: None,
                owner_pid: Some(std::process::id()),
                plan_scope: plan_scope.map(str::to_owned),
            },
        )?
        .operation_id;
        let entry = entry_id(&operation)?;
        let rows: Vec<Value> = text.lines().skip_while(|line| *line != "| check | state | command | summary |").skip(2).take_while(|line| line.starts_with("| ")).map(|line| {
            let fields: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
            json!({"check": fields.first(), "state": fields.get(1), "command": fields.get(2), "summary": fields.get(3)})
        }).collect();
        let content = json!({"gate": gate, "mode": mode, "command": std::env::args().collect::<Vec<_>>(), "receipt_path": path, "receipt_text": text, "receipt_sha256": digest_bytes(text.as_bytes()), "results": rows});
        EvidenceStore::open(&common)?.publish(&event(
            &entry,
            &operation,
            &format!("{operation}-gate"),
            "gate",
            "gate-result",
            content,
        ))?;
        Ok((common, operation))
    })();
    if let Err(error) = &capture {
        eprintln!("gate evidence capture failed: {error}");
    }
    let result = write();
    if let Ok((common, operation)) = capture {
        let recorded = (|| -> Result<(), CaptureError> {
            let entry = entry_id(&operation)?;
            let content = json!({"status": if result.is_ok() { "pass" } else { "fail" }, "error": result.as_ref().err().map(ToString::to_string)});
            EvidenceStore::open(&common)?.publish(&event(
                &entry,
                &operation,
                &format!("{operation}-write"),
                "gate",
                "receipt-write",
                content,
            ))?;
            end(&common, &operation, "completed", None, None)
        })();
        if let Err(error) = recorded {
            eprintln!("gate evidence capture failed: {error}");
        }
    }
    result
}

pub(super) fn correction_json(bytes: &[u8]) -> Result<Value, CaptureError> {
    let value = serde_json::from_slice(bytes).map_err(|e| CaptureError(e.to_string()))?;
    let mut objects: Vec<BTreeSet<String>> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => objects.push(BTreeSet::new()),
            b'}' => {
                objects.pop();
            }
            b'"' => {
                let start = index;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    if bytes[index] == b'\\' {
                        index += 1;
                    }
                    index += 1;
                }
                let mut next = index + 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                if bytes.get(next) == Some(&b':') {
                    let key: String = serde_json::from_slice(&bytes[start..=index])
                        .map_err(|e| CaptureError(e.to_string()))?;
                    if objects
                        .last_mut()
                        .is_some_and(|keys| !keys.insert(key.clone()))
                    {
                        return Err(CaptureError(format!("duplicate key `{key}`")));
                    }
                }
            }
            _ => {}
        }
        index += 1;
    }
    Ok(value)
}

pub(super) fn correction_fields(value: &Value, keys: &[&str]) -> Result<(), CaptureError> {
    let fields = value
        .as_object()
        .ok_or_else(|| CaptureError("expected an object".into()))?;
    if fields.len() != keys.len() || !keys.iter().all(|key| fields.contains_key(*key)) {
        return Err(CaptureError(format!(
            "expected only these required keys: {}",
            keys.join(", ")
        )));
    }
    Ok(())
}

pub(super) fn correction_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, CaptureError> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| CaptureError(format!("{field} must be a non-empty string")))
}

pub(super) fn correction_store_id(value: &Value) -> Result<&str, CaptureError> {
    let id = correction_text(value, "identifier")?;
    let stem = id.split('.').next().unwrap_or(id).to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"));
    if id.len() > 128
        || !id.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || id.contains("..")
        || device
    {
        return Err(CaptureError(format!("invalid store identifier `{id}`")));
    }
    Ok(id)
}

pub(super) fn correction_digest(value: &Value) -> Result<&str, CaptureError> {
    let digest = correction_text(value, "sha256")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(CaptureError(
            "sha256 must contain 64 lowercase hexadecimal digits".into(),
        ));
    }
    Ok(digest)
}

pub(super) fn correction_refs(value: &Value) -> Result<&[Value], CaptureError> {
    let refs = value
        .as_array()
        .ok_or_else(|| CaptureError("evidence_refs must be an array".into()))?;
    for reference in refs {
        correction_fields(reference, &["evidence_id", "sha256"])?;
        correction_text(&reference["evidence_id"], "evidence_id")?;
        correction_digest(&reference["sha256"])?;
    }
    Ok(refs)
}

pub(super) fn correction_effective_time(value: &Value) -> Result<Option<u64>, CaptureError> {
    if value.is_null() {
        return Ok(None);
    }
    if let Some(milliseconds) = value.as_u64() {
        return Ok(Some(milliseconds));
    }
    let invalid = || {
        CaptureError(
            "rule.effective_at must be Unix milliseconds, an RFC 3339 timestamp, or null".into(),
        )
    };
    let pattern = regex::Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[Tt]([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]{1,9}))?([Zz]|[+-][0-9]{2}:[0-9]{2})$")
        .map_err(|e| CaptureError(e.to_string()))?;
    let parts = pattern
        .captures(value.as_str().ok_or_else(invalid)?)
        .ok_or_else(invalid)?;
    let number = |index| {
        parts
            .get(index)
            .ok_or_else(invalid)?
            .as_str()
            .parse::<i64>()
            .map_err(|_| invalid())
    };
    let (year, month, day) = (number(1)?, number(2)?, number(3)?);
    let (hour, minute, second) = (number(4)?, number(5)?, number(6)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return Err(invalid()),
    };
    if year < 1970 || !(1..=month_days).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return Err(invalid());
    }
    let zone = parts.get(8).ok_or_else(invalid)?.as_str();
    let offset = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        let hours = zone[1..3].parse::<i64>().map_err(|_| invalid())?;
        let minutes = zone[4..6].parse::<i64>().map_err(|_| invalid())?;
        if hours > 23 || minutes > 59 {
            return Err(invalid());
        }
        (hours * 3600 + minutes * 60) * if zone.starts_with('-') { -1 } else { 1 }
    };
    let year = year - i64::from(month <= 2);
    let era = year / 400;
    let era_year = year - era * 400;
    let march_month = month + if month > 2 { -3 } else { 9 };
    let days = era * 146097 + era_year * 365 + era_year / 4 - era_year / 100
        + (153 * march_month + 2) / 5
        + day
        - 1
        - 719468;
    let fraction = parts
        .get(7)
        .map(|part| format!("{:0<3}", part.as_str()))
        .map(|fraction| {
            fraction[..3]
                .parse::<i64>()
                .map(|milliseconds| {
                    milliseconds + i64::from(fraction[3..].bytes().any(|digit| digit != b'0'))
                })
                .map_err(|_| invalid())
        })
        .transpose()?
        .unwrap_or(0);
    let milliseconds =
        (days * 86400 + hour * 3600 + minute * 60 + second - offset) * 1000 + fraction;
    u64::try_from(milliseconds).map(Some).map_err(|_| invalid())
}

pub(crate) fn correction_input(bytes: &[u8]) -> Result<Value, CaptureError> {
    let input = correction_json(bytes)?;
    correction_fields(
        &input,
        &[
            "schema_version",
            "correction_id",
            "revision",
            "incident_ids",
            "mechanism",
            "rule",
            "verification",
            "register_sha256",
        ],
    )?;
    if input["schema_version"].as_u64() != Some(1)
        || !input["revision"].as_u64().is_some_and(|n| n > 0)
    {
        return Err(CaptureError(
            "schema_version must be 1 and revision must be positive".into(),
        ));
    }
    let id = correction_store_id(&input["correction_id"])?;
    correction_store_id(&json!(format!("correction-{id}-r{}", input["revision"])))?;
    let incidents = input["incident_ids"]
        .as_array()
        .ok_or_else(|| CaptureError("incident_ids must be an array".into()))?;
    let mut unique = BTreeSet::new();
    for incident in incidents {
        if !unique.insert(correction_store_id(incident)?) {
            return Err(CaptureError("incident_ids must be unique".into()));
        }
    }
    let mechanism = &input["mechanism"];
    if !mechanism.is_null() {
        correction_fields(
            mechanism,
            &["mechanism_id", "path", "level", "reason_for_level"],
        )?;
        correction_store_id(&mechanism["mechanism_id"])?;
        for field in ["path", "reason_for_level"] {
            correction_text(&mechanism[field], field)?;
        }
        if !matches!(
            mechanism["level"].as_str(),
            Some("architecture" | "type" | "lint-ci" | "behavior-test" | "judgment")
        ) {
            return Err(CaptureError("invalid mechanism.level".into()));
        }
    }
    let rule = &input["rule"];
    correction_fields(
        rule,
        &["rule_id", "version", "effective_at", "evidence_refs"],
    )?;
    correction_text(&rule["rule_id"], "rule_id")?;
    if !rule["version"].is_null() && !rule["version"].as_u64().is_some_and(|n| n > 0) {
        correction_text(&rule["version"], "rule.version")?;
    }
    correction_effective_time(&rule["effective_at"])?;
    correction_refs(&rule["evidence_refs"])?;
    let verification = &input["verification"];
    correction_fields(verification, &["status", "evidence_refs"])?;
    if !matches!(
        verification["status"].as_str(),
        Some("pass" | "fail" | "not-run" | "unknown")
    ) {
        return Err(CaptureError("invalid verification.status".into()));
    }
    let refs = correction_refs(&verification["evidence_refs"])?;
    if matches!(verification["status"].as_str(), Some("pass" | "fail")) && refs.is_empty() {
        return Err(CaptureError(
            "pass and fail verification require evidence".into(),
        ));
    }
    correction_digest(&input["register_sha256"])?;
    Ok(input)
}

pub(super) fn correction_records(
    common: &Path,
    store: &EvidenceStore,
) -> Result<Vec<EvidenceRecord>, CaptureError> {
    let mut records = Vec::new();
    for directory in fs::read_dir(common.join("gal/evidence/v1"))? {
        let directory = directory?;
        if directory.file_type()?.is_dir() {
            let scope = directory.file_name().to_string_lossy().into_owned();
            records.extend(entries(store, &scope)?);
        }
    }
    Ok(records)
}

pub(super) fn correction_metric_input(
    correction: &EvidenceRecord,
    mut records: Vec<EvidenceRecord>,
) -> Result<MetricInput, CaptureError> {
    records.retain(|record| {
        record.recorded_at_unix_ms <= correction.recorded_at_unix_ms
            && !(record.run_id == correction.run_id
                && record.operation_id == correction.operation_id
                && record.source_kind == "operation-end")
            && !(record.source_kind == "correction"
                && record.content["correction_id"] == correction.content["correction_id"]
                && record.content["revision"].as_u64() > correction.content["revision"].as_u64())
    });
    let mut scoped_evidence = Vec::new();
    let mut evidence_ids = BTreeMap::new();
    for record in &records {
        let digest = record_digest(record)?;
        let in_entry = record.run_id == correction.run_id;
        if in_entry {
            evidence_ids.insert(record.event_id.clone(), digest.clone());
        }
        let (membership, association_basis) = match (record.source_kind.as_str(), in_entry) {
            ("correction", _) => (EvidenceMembership::Context, "committed-correction"),
            (_, true) => (EvidenceMembership::Run, "run-scope"),
            _ => (EvidenceMembership::Context, "project-scope"),
        };
        scoped_evidence.push(ScopedEvidence {
            scope: record.run_id.clone(),
            event_id: record.event_id.clone(),
            digest,
            membership,
            association_basis: association_basis.into(),
        });
    }
    MetricInput::from_frozen(&FrozenInputs {
        run_id: correction.run_id.clone(),
        cutoff_unix_ms: correction.recorded_at_unix_ms,
        scoped_evidence,
        records,
        missing_references: Vec::new(),
        evidence_ids,
        usage_evidence_ids: BTreeMap::new(),
        snapshot_ids: BTreeMap::new(),
        observations: Vec::new(),
        intervals: Vec::new(),
    })
    .map_err(|error| CaptureError(error.to_string()))
}

pub(super) fn correction_associations(
    correction: &EvidenceRecord,
    records: Vec<EvidenceRecord>,
) -> Result<Value, CaptureError> {
    let input = correction_metric_input(correction, records)?;
    let report = correction_effectiveness(&input, "actual", CorrectionScope::Project)
        .map_err(|error| CaptureError(error.to_string()))?;
    let assessment = report
        .corrections
        .iter()
        .find(|assessment| {
            correction.content["correction_id"] == assessment.correction_id.as_str()
                && correction.content["revision"].as_u64() == Some(assessment.revision)
        })
        .ok_or_else(|| CaptureError(format!("missing assessment for `{}`", correction.event_id)))?;
    let mut sources = BTreeSet::new();
    let mut unresolved = false;
    for reference in correction.content["incident_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let candidates: BTreeSet<_> = report
            .catalog
            .aliases()
            .iter()
            .filter(|((_, alias), _)| alias == reference)
            .flat_map(|(_, incidents)| incidents)
            .collect();
        if candidates.len() == 1 {
            sources.extend(candidates);
        } else {
            unresolved = true;
        }
    }
    let associations: BTreeMap<_, _> = assessment
        .candidates
        .iter()
        .filter_map(|candidate| candidate.incident.as_ref())
        .map(|incident| (incident, "unknown"))
        .chain(
            assessment
                .confirmed
                .iter()
                .map(|incident| (incident, "recurrence")),
        )
        .filter(|(incident, _)| !sources.contains(incident))
        .map(|(incident, status)| (incident.incident_id(), status))
        .collect();
    let source_ids: BTreeSet<_> = sources
        .iter()
        .map(|incident| incident.incident_id())
        .collect();
    Ok(
        json!({"source_incident_ids":source_ids,"source_association":if sources.is_empty() || unresolved {"unknown"} else {"known"},
        "incidents":associations.into_iter().map(|(id,status)| json!({"incident_id":id,"status":status})).collect::<Vec<_>>(),
        "recurrence_count":assessment.confirmed_count,"recurrence_denominator":"unavailable"}),
    )
}
