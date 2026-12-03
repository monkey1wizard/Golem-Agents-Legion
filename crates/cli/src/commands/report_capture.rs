use super::pipeline_preflight::{bind_orchestrator, OrchestratorRecord};
use fs2::FileExt;
use pipeline::coordinator::AttemptOwnership;
#[cfg(not(test))]
use pipeline::report::metrics::correction_effectiveness;
use pipeline::{
    report::{
        metrics::{CorrectionScope, MetricInput},
        read_design_roster_version, EvidenceMembership, EvidenceRecord, EvidenceStore,
        FrozenInputs, ScopedEvidence,
    },
    usage::{digest_bytes, store::record_digest, StoreError},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
use tests::observe_correction_effectiveness as correction_effectiveness;

#[derive(Debug)]
pub(crate) struct CaptureError(pub(crate) String);
impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl From<StoreError> for CaptureError {
    fn from(e: StoreError) -> Self {
        Self(e.to_string())
    }
}
impl From<std::io::Error> for CaptureError {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}

pub(crate) struct BeginInput {
    pub phase: String,
    pub invocation_id: String,
    pub run_id: Option<String>,
    pub worktree: PathBuf,
    pub host: String,
    pub host_session: Option<String>,
    pub owner_pid: Option<u32>,
    /// Plan scope the caller verified. `None` associates the operation with no plan, so only a
    /// whole-worktree closure refuses it.
    pub plan_scope: Option<String>,
}
pub(crate) struct BeginOutcome {
    pub operation_id: String,
    pub binding: Value,
}

pub(crate) struct ReceiptObservation {
    common_dir: Option<PathBuf>,
    operation_id: Option<String>,
    expected: Value,
    expected_envelope: Value,
    actual: Value,
    actual_context: Value,
    parse_result: Value,
    receipt_sha256: Option<String>,
    receipt_text: Option<String>,
    verification: Value,
    freshness: Value,
}

fn receipt_field<'a>(text: &'a str, field: &str) -> Result<Option<&'a str>, String> {
    let prefix = format!("{field}: ");
    let mut values = text.lines().filter_map(|line| line.strip_prefix(&prefix));
    let value = values.next().map(str::trim);
    if values.next().is_some() {
        return Err(format!("duplicate receipt field {field}"));
    }
    Ok(value)
}

fn compare_receipt_value(expected: Value, observed: Value, reason: &str) -> Value {
    if expected.is_null() || observed.is_null() {
        json!({"status":"unknown", "expected":expected, "observed":observed, "reason":reason})
    } else {
        json!({"status":if expected == observed { "pass" } else { "fail" },
            "expected":expected, "observed":observed})
    }
}

fn receipt_freshness(text: &str, expected: &Value, actual: &Value) -> Value {
    let field = |name| receipt_field(text, name).ok().flatten().map(str::to_owned);
    let worktree_root = super::pipeline_execution::current_worktree_root()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    let worktree = worktree_root
        .as_ref()
        .map(|path| super::pipeline_execution::binding_path_text(path));
    let observed_worktree = field("worktree_root").or_else(|| {
        let coordinator = actual["coordinator_path"].as_str()?;
        let state: pipeline::coordinator::CoordinatorState =
            serde_json::from_slice(&read_scope_file(Path::new(coordinator)).ok()??).ok()?;
        Some(state.execution_binding?.worktree_root)
    });
    let prompt_hash = field("prompt_sha256");
    let prompt_path = prompt_hash.as_ref().and_then(|_| field("prompt_path"));
    let current_prompt_hash = prompt_path
        .as_ref()
        .and_then(|path| Path::new(path).canonicalize().ok())
        .filter(|path| {
            worktree_root
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
        })
        .and_then(|path| fs::read(path).ok())
        .map(|bytes| digest_bytes(&bytes));
    let prompt_comparison = if actual.is_null() && prompt_hash.is_some() {
        json!({"status":"unknown", "expected":current_prompt_hash, "observed":prompt_hash,
            "reason":"receipt-envelope-unavailable"})
    } else {
        compare_receipt_value(
            json!(current_prompt_hash),
            json!(prompt_hash),
            if prompt_hash.is_none() {
                "receipt-has-no-prompt-hash"
            } else {
                "current-prompt-unavailable"
            },
        )
    };
    let expires_at = field("expires_at");
    let checked_at = now();
    let expiration = match expires_at
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok())
    {
        Some(deadline) if !actual.is_null() => {
            json!({"status":if checked_at <= deadline { "pass" } else { "fail" },
            "expected":{"checked_at_unix_seconds":checked_at}, "observed":{"expires_at_unix_seconds":deadline}})
        }
        Some(deadline) => {
            json!({"status":"unknown", "expected":{"checked_at_unix_seconds":checked_at},
            "observed":{"expires_at_unix_seconds":deadline}, "reason":"receipt-envelope-unavailable"})
        }
        None => json!({"status":"unknown", "expected":null, "observed":expires_at,
            "reason":if expires_at.is_some() { "unparseable-expiration" } else { "receipt-has-no-expiration" }}),
    };
    let verdict = field("overall");
    let mut conditions = json!({
        "worktree_root":compare_receipt_value(json!(worktree), json!(observed_worktree), "receipt-worktree-unavailable"),
        "executable_sha256":compare_receipt_value(expected["executable_sha256"].clone(), actual["executable_sha256"].clone(), "receipt-envelope-unavailable"),
        "execution_binding_sha256":compare_receipt_value(expected["execution_binding_sha256"].clone(), actual["execution_binding_sha256"].clone(), "receipt-envelope-unavailable"),
        "prompt_sha256":prompt_comparison,
        "expiration":expiration,
        "receipt_verdict":compare_receipt_value(json!("pass"), json!(verdict), "receipt-has-no-verdict")
    });
    for (field, condition) in [
        ("worktree_root", "worktree_root"),
        ("prompt_sha256", "prompt_sha256"),
        ("prompt_path", "prompt_sha256"),
        ("expires_at", "expiration"),
        ("overall", "receipt_verdict"),
    ] {
        if let Err(error) = receipt_field(text, field) {
            conditions[condition]["status"] = json!("unknown");
            conditions[condition]["reason"] = json!("duplicate-receipt-field");
            conditions[condition]["error"] = json!(error);
            conditions[condition]["observed_fields"][field] = json!(text
                .lines()
                .filter_map(|line| line.strip_prefix(&format!("{field}: ")))
                .collect::<Vec<_>>());
        }
    }
    conditions
}

fn envelope_value(envelope: &super::finalize_check::ReceiptEnvelope) -> Value {
    json!({"binding_scope":envelope.binding_scope,
        "execution_binding_sha256":envelope.execution_binding_sha256,
        "executable_path":envelope.executable_path,
        "executable_sha256":envelope.executable_sha256,
        "plan_scope":envelope.plan_scope,
        "coordinator_path":envelope.coordinator_path})
}

impl ReceiptObservation {
    /// `plan_scope` is the scope the caller verified. The receipt path never supplies it.
    pub(crate) fn start(
        consumer: &str,
        path: &Path,
        expected: Value,
        plan_scope: Option<&str>,
    ) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let worktree = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let invocation_id = format!(
            "{}-{}-{}",
            std::process::id(),
            now(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let common_dir = super::usage::git_common_dir_in(&worktree);
        let started = common_dir.as_ref().map_err(Clone::clone).and_then(|dir| {
            begin(
                dir,
                BeginInput {
                    phase: "receipt-verification".into(),
                    invocation_id,
                    run_id: None,
                    worktree: worktree.clone(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: Some(std::process::id()),
                    plan_scope: plan_scope.map(str::to_owned),
                },
            )
            .map_err(|e| e.to_string())
        });
        let operation_id = match started {
            Ok(outcome) => {
                let entry =
                    entry_id(&outcome.operation_id).expect("begin returned invalid operation id");
                let store =
                    EvidenceStore::open(common_dir.as_ref().unwrap()).map_err(|e| e.to_string());
                let result = store.and_then(|store| {
                    store
                        .publish(&event(
                            &entry,
                            &outcome.operation_id,
                            &format!("{}-expected", outcome.operation_id),
                            "receipt-verification",
                            "verification-expected",
                            json!({"producer":"receipt-verification", "consumer": consumer,
                        "validation_method":"receipt-envelope-and-consumer-checks",
                        "receipt_path": path, "expected": expected}),
                        ))
                        .map_err(|e| e.to_string())
                });
                match result {
                    Ok(_) => Some(outcome.operation_id),
                    Err(error) => {
                        eprintln!("receipt observation failed: {error}");
                        None
                    }
                }
            }
            Err(error) => {
                eprintln!("receipt observation failed: {error}");
                None
            }
        };
        Self {
            common_dir: common_dir.ok(),
            operation_id,
            expected,
            expected_envelope: Value::Null,
            actual: Value::Null,
            actual_context: Value::Null,
            parse_result: json!({"status":"not-run"}),
            receipt_sha256: None,
            receipt_text: None,
            verification: json!({"status":"not-run"}),
            freshness: Value::Null,
        }
    }

    pub(crate) fn receipt(&mut self, text: &str) {
        self.receipt_sha256 = Some(digest_bytes(text.as_bytes()));
        self.receipt_text = Some(text.to_owned());
        let scope = self.expected["binding_scope"]
            .as_str()
            .or_else(|| receipt_field(text, "binding_scope").ok().flatten())
            .unwrap_or("standalone");
        if let Ok(expected) = super::finalize_check::receipt_envelope(Some(scope), None) {
            self.expected_envelope = envelope_value(&expected);
        }
        self.actual_context = json!(["gate", "mode", "gate_attempt_id", "repair_round"]
            .into_iter()
            .map(|field| (
                field.to_owned(),
                json!(text
                    .lines()
                    .filter_map(|line| {
                        line.strip_prefix(field)
                            .and_then(|value| value.strip_prefix(": "))
                    })
                    .collect::<Vec<_>>())
            ))
            .collect::<serde_json::Map<_, _>>());
        match super::finalize_check::parse_receipt_envelope(text) {
            Ok(actual) => {
                self.actual = envelope_value(&actual);
                self.parse_result = json!({"status":"pass"});
            }
            Err(error) => self.parse_result = json!({"status":"fail", "error":error}),
        }
        self.freshness = receipt_freshness(text, &self.expected_envelope, &self.actual);
    }

    pub(crate) fn verify(
        &mut self,
        text: &str,
        expected: &super::finalize_check::ReceiptEnvelope,
    ) -> Result<(), String> {
        self.expected_envelope = envelope_value(expected);
        self.freshness = receipt_freshness(text, &self.expected_envelope, &self.actual);
        let result = super::finalize_check::verify_receipt_envelope(text, expected);
        self.verification = match &result {
            Ok(()) => json!({"status":"pass"}),
            Err(error) => json!({"status":"fail", "error":error}),
        };
        result
    }

    pub(crate) fn finish(&self, result: &Result<(), String>) {
        let (Some(dir), Some(op)) = (&self.common_dir, &self.operation_id) else {
            return;
        };
        let eligibility = if result.is_ok() {
            json!(true)
        } else if self.receipt_text.is_some() {
            json!(false)
        } else {
            Value::Null
        };
        let outcome = (|| -> Result<(), CaptureError> {
            let entry = entry_id(op)?;
            let store = EvidenceStore::open(dir)?;
            let read_result = if self.receipt_text.is_some() {
                json!({"status":"pass"})
            } else {
                json!({"status":"fail","error":result.as_ref().err()})
            };
            let context = [
                ("gate", "gate"),
                ("mode", "mode"),
                ("attempt", "gate_attempt_id"),
                ("round", "repair_round"),
            ].into_iter().map(|(expected, actual)| {
                (actual.to_owned(), json!({"expected":self.expected[expected],"observed":self.actual_context[actual]}))
            }).collect::<serde_json::Map<_, _>>();
            let content = json!({"expected":self.expected,"expected_envelope":self.expected_envelope,"actual":self.actual,"actual_context":self.actual_context,
                "receipt_sha256":self.receipt_sha256,"receipt_text":self.receipt_text,"read_result":read_result,"parse_result":self.parse_result,
                "freshness":{"envelope":self.verification,"repair_context":context,"conditions":self.freshness},
                "envelope_verification":self.verification,"run_association":"unknown","consumption_eligible":eligibility,
                "decision":if result.is_ok() { "accept" } else { "reject" },
                "error":result.as_ref().err()});
            store.publish(&event(
                &entry,
                op,
                &format!("{op}-verification"),
                "receipt-verification",
                "verification",
                content,
            ))?;
            end(dir, op, "completed", None, None)?;
            Ok(())
        })();
        if let Err(error) = outcome {
            eprintln!("receipt observation failed: {error}");
        }
    }
}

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
        let common = super::usage::git_common_dir_in(&worktree).map_err(CaptureError)?;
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

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
fn event(run: &str, op: &str, id: &str, phase: &str, kind: &str, content: Value) -> EvidenceRecord {
    EvidenceRecord {
        schema_version: 1,
        event_id: id.into(),
        operation_id: op.into(),
        run_id: run.into(),
        plan_generation: None,
        task_id: None,
        attempt_id: None,
        parent_attempt_id: None,
        phase: phase.into(),
        source_kind: kind.into(),
        source_version: "1".into(),
        recorded_at_unix_ms: now(),
        content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap_or_default()),
        content,
    }
}
fn entries(store: &EvidenceStore, run: &str) -> Result<Vec<EvidenceRecord>, CaptureError> {
    let mut result = Vec::new();
    let mut after = None;
    loop {
        let page = store.list_page(run, after.as_deref(), 256)?;
        for item in page.entries {
            result.push(store.read(run, &item.record_id)?);
        }
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    Ok(result)
}

fn correction_json(bytes: &[u8]) -> Result<Value, CaptureError> {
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

fn correction_fields(value: &Value, keys: &[&str]) -> Result<(), CaptureError> {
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

fn correction_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, CaptureError> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| CaptureError(format!("{field} must be a non-empty string")))
}

fn correction_store_id(value: &Value) -> Result<&str, CaptureError> {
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

fn correction_digest(value: &Value) -> Result<&str, CaptureError> {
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

fn correction_refs(value: &Value) -> Result<&[Value], CaptureError> {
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

fn correction_effective_time(value: &Value) -> Result<Option<u64>, CaptureError> {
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

fn correction_records(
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

fn correction_metric_input(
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

fn correction_associations(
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
    correction_digest(&input["source_evidence_sha256"])?;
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
    correction_refs(&input["evidence_refs"])?;
    Ok(input)
}

fn criterion_section(text: &str, heading: &str) -> Option<String> {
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

fn criterion_owner_evidence(text: &str, owner_id: &str) -> Option<BTreeMap<String, String>> {
    let section = text.split_once("#### Owner Acceptance Evidence")?.1;
    let mut table = section
        .lines()
        .take_while(|line| !line.starts_with('#'))
        .filter(|line| line.trim().starts_with('|'));
    let headers = super::finalize_check::split_md_row(table.next()?);
    let id_column = headers.iter().position(|cell| cell == "ID")?;
    let mut rows = table
        .map(super::finalize_check::split_md_row)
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
    let contract = super::test_plan_table::parse_criterion_contract(&text).ok()??;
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
            let headers = super::finalize_check::split_md_row(table.next()?);
            let id_column = headers.iter().position(|cell| cell == "ID")?;
            let rows = table
                .map(super::finalize_check::split_md_row)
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
    let Some(contract) = super::test_plan_table::parse_criterion_contract(&text)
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
    input: Value,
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
    let run = correction_text(&input["run_id"], "run_id")?;
    let receipt = repo.join(
        super::dispatch::resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md")
            .map_err(CaptureError)?,
    );
    if resolve_run(common, &receipt) != RunAssociation::Bound(run.to_owned()) {
        return Err(CaptureError("criterion run binding mismatch".into()));
    }
    let scope = super::dispatch::resolve_scope(&prompt).map_err(CaptureError)?;
    refuse_closed_worktree(common, repo, Some(&scope), Some(run))?;
    let task = correction_text(&input["task_id"], "task_id")?;
    let membership = super::dispatch::load_criterion_membership(repo, &prompt, task)
        .map_err(CaptureError)?
        .ok_or_else(|| CaptureError("missing frozen criterion membership".into()))?;
    let binding: pipeline::report::CriterionBinding =
        serde_json::from_value(input["binding"].clone())
            .map_err(|error| CaptureError(error.to_string()))?;
    if !membership.bindings.contains(&binding) {
        return Err(CaptureError("criterion binding mismatch".into()));
    }
    let source = correction_text(&input["source_kind"], "source_kind")?;
    let text = fs::read_to_string(&prompt)?;
    let contract = super::test_plan_table::parse_criterion_contract(&text)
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
    let operation = correction_text(&input["source_operation_id"], "source_operation_id")?;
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
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RunAssociation {
    Bound(String),
    None,
    Unknown,
}

pub(crate) struct PipelineObservation {
    common: PathBuf,
    pub run: RunAssociation,
    operation: String,
    plan_scope: Option<String>,
    receipt: Option<PathBuf>,
    coordinator: Option<PathBuf>,
    before: Value,
    worktree: PathBuf,
    changes_before: Value,
    request: Value,
    invariants: serde_json::Map<String, Value>,
    started: std::time::Instant,
}

fn coordinator_snapshot(path: &Path) -> Value {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(state) => json!({"status":"present", "state":state}),
            Err(error) => json!({"status":"malformed", "error":error.to_string()}),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({"status":"absent"}),
        Err(error) => json!({"status":"unavailable", "error":error.to_string()}),
    }
}

fn working_tree_changes(repo: &Path) -> Value {
    match std::process::Command::new("git")
        .current_dir(repo)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
    {
        Ok(output) if output.status.success() => match String::from_utf8(output.stdout) {
            Ok(text) => json!({"status":"observed", "porcelain":text}),
            Err(error) => json!({"status":"unavailable", "error":error.to_string()}),
        },
        Ok(output) => {
            json!({"status":"unavailable", "exit_code":output.status.code(),"stderr":String::from_utf8_lossy(&output.stderr)})
        }
        Err(error) => json!({"status":"unavailable", "error":error.to_string()}),
    }
}

impl PipelineObservation {
    pub(crate) fn start(repo: &Path, prompt: &Path, request: Value) -> Option<Self> {
        Self::start_inner(repo, Some(prompt), request)
    }

    pub(crate) fn unscoped(repo: &Path, request: Value) -> Option<Self> {
        Self::start_inner(repo, None, request)
    }

    fn start_inner(repo: &Path, prompt: Option<&Path>, request: Value) -> Option<Self> {
        let result = (|| -> Result<Self, CaptureError> {
            let common = super::usage::git_common_dir_in(repo).map_err(CaptureError)?;
            let receipt = prompt
                .map(|prompt| {
                    super::dispatch::resolve_receipt_path(
                        Some(prompt),
                        None,
                        "preflight.receipt.md",
                    )
                    .map(|path| repo.join(path))
                    .map_err(CaptureError)
                })
                .transpose()?;
            // Only a prompt that exists names a plan scope. Closure is checked before any
            // scope directory is created.
            let prompt = prompt.filter(|prompt| repo.join(prompt).is_file() || prompt.is_file());
            let plan_scope = prompt
                .map(super::dispatch::resolve_scope)
                .transpose()
                .map_err(CaptureError)?;
            if plan_scope.is_some() {
                refuse_closed_worktree(&common, repo, plan_scope.as_deref(), None)?;
            }
            if let (Some(receipt), Some(_)) = (&receipt, &plan_scope) {
                fs::create_dir_all(
                    receipt
                        .parent()
                        .ok_or_else(|| CaptureError("missing pipeline scope".into()))?,
                )?;
            }
            let run = receipt
                .as_ref()
                .map(|receipt| resolve_run(&common, receipt))
                .unwrap_or(RunAssociation::None);
            let coordinator = receipt
                .as_ref()
                .map(|receipt| receipt.with_file_name("coordinator.json"));
            let before = coordinator
                .as_deref()
                .map(coordinator_snapshot)
                .unwrap_or_else(|| json!({"status":"absent"}));
            let operation = begin(
                &common,
                BeginInput {
                    phase: "pipeline-observation".into(),
                    plan_scope: plan_scope.clone(),
                    invocation_id: format!(
                        "{}-{}",
                        std::process::id(),
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    ),
                    run_id: None,
                    worktree: repo.to_path_buf(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: Some(std::process::id()),
                },
            )?
            .operation_id;
            let observation = Self {
                common,
                run,
                operation,
                plan_scope,
                receipt,
                coordinator,
                before,
                worktree: repo.to_path_buf(),
                changes_before: working_tree_changes(repo),
                request,
                invariants: serde_json::Map::new(),
                started: std::time::Instant::now(),
            };
            observation.publish(
                "transition-expected",
                json!({"request":observation.request,"before":observation.before}),
            )?;
            Ok(observation)
        })();
        match result {
            Ok(observation) => Some(observation),
            Err(error) => {
                eprintln!("pipeline evidence capture failed: {error}");
                None
            }
        }
    }

    fn publish(&self, kind: &str, content: Value) -> Result<(), CaptureError> {
        let run = match &self.run {
            RunAssociation::Bound(run) => run.clone(),
            _ => entry_id(&self.operation)?,
        };
        EvidenceStore::open(&self.common)?.publish(&event(
            &run,
            &self.operation,
            &format!("{}-{kind}", self.operation),
            "pipeline",
            kind,
            content,
        ))?;
        Ok(())
    }

    pub(crate) fn invariant(&mut self, id: &str, passed: bool) {
        if self
            .invariants
            .get(id)
            .is_some_and(|result| result["status"] == "fail")
        {
            return;
        }
        self.invariants.insert(
            id.into(),
            json!({"status":if passed { "pass" } else { "fail" }}),
        );
    }

    pub(crate) fn association(&self) -> RunAssociation {
        match &self.run {
            RunAssociation::Bound(run) => RunAssociation::Bound(run.clone()),
            RunAssociation::None => RunAssociation::None,
            RunAssociation::Unknown => RunAssociation::Unknown,
        }
    }

    /// Ends the pipeline operation of this run on a true pipeline termination. `None` records
    /// completion. A stop reason records a stop.
    pub(crate) fn terminate_pipeline(&mut self, stop: Option<&str>) {
        self.refresh_association();
        let result = (|| -> Result<(), CaptureError> {
            let (Some(receipt), RunAssociation::Bound(run)) = (&self.receipt, &self.run) else {
                return Ok(());
            };
            if let Some(operation) = end_pipeline_operation(&self.common, receipt, run, stop)? {
                println!("terminal_operation_id: {operation}");
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("pipeline evidence capture failed: {error}");
        }
    }

    /// Reads the run association again, since a guarded entry can bind the run after the
    /// observation started.
    pub(crate) fn refresh_association(&mut self) {
        let Some(receipt) = self.receipt.as_ref() else {
            return;
        };
        let resolved = resolve_run(&self.common, receipt);
        if !matches!(
            (&self.run, &resolved),
            (RunAssociation::None, RunAssociation::Unknown)
        ) {
            self.run = resolved;
        }
    }

    /// Opens a new pipeline operation before a bound run writes again after a terminal stop. A run
    /// with an open operation, or with no earlier one, is left unchanged.
    pub(crate) fn resume_pipeline_operation(&mut self) -> Result<(), CaptureError> {
        let (RunAssociation::Bound(run), Some(receipt)) = (self.association(), &self.receipt)
        else {
            return Ok(());
        };
        if pipeline_operation(&self.common, receipt, &run)?.is_some()
            || !entries(&EvidenceStore::open(&self.common)?, &run)?
                .iter()
                .any(|record| record.source_kind == "operation-begin" && record.phase == "pipeline")
        {
            return Ok(());
        }
        let worktree = self.worktree.clone();
        let operation = self.pipeline_operation(&run, &worktree, None, None)?;
        println!("operation_id: {operation}");
        Ok(())
    }
    pub(crate) fn pipeline_operation(
        &mut self,
        run: &str,
        repo: &Path,
        host: Option<&str>,
        session: Option<&str>,
    ) -> Result<String, CaptureError> {
        let operation = begin(
            &self.common,
            BeginInput {
                phase: "pipeline".into(),
                plan_scope: self.plan_scope.clone(),
                invocation_id: self.operation.clone(),
                run_id: Some(run.into()),
                worktree: repo.to_path_buf(),
                host: host.unwrap_or("gal").into(),
                host_session: session.map(str::to_owned),
                owner_pid: None,
            },
        )?
        .operation_id;
        let receipt = self
            .receipt
            .as_ref()
            .ok_or_else(|| CaptureError("pipeline scope unavailable".into()))?;
        associate_run(&self.common, receipt, run, &operation)?;
        self.run = RunAssociation::Bound(run.into());
        Ok(operation)
    }

    pub(crate) fn finish(mut self, exit: gal_engine::ExitCode, detail: Value) {
        let result = (|| -> Result<(), CaptureError> {
            if let RunAssociation::Bound(run) = &self.run {
                let store = EvidenceStore::open(&self.common)?;
                let entry = entry_id(&self.operation)?;
                for id in [
                    &self.operation,
                    &format!("{}-transition-expected", self.operation),
                ] {
                    match store.read(&entry, id) {
                        Ok(mut record) => {
                            record.run_id = run.clone();
                            store.publish(&record)?;
                        }
                        Err(StoreError::NotFound(_)) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            let after = self
                .coordinator
                .as_deref()
                .map(coordinator_snapshot)
                .unwrap_or_else(|| json!({"status":"absent"}));
            let coordinated = [&self.before, &after]
                .iter()
                .any(|snapshot| snapshot["state"]["profile"] == "codex_stop_v1");
            for id in [
                "inv-authorization-binding",
                "inv-allowed-edge",
                "inv-completed-evidence",
                "inv-single-custody",
                "inv-terminal-quiescence",
            ] {
                if !coordinated || !self.invariants.contains_key(id) {
                    self.invariants.insert(id.into(), json!({"status":"not-evaluated", "reason":if coordinated { "boundary-check-not-run" } else { "no-coordinator" }}));
                }
            }
            let association = match &self.run {
                RunAssociation::Bound(_) => "bound",
                RunAssociation::None => "no-bound-run",
                RunAssociation::Unknown => "run-association-unknown",
            };
            let required_receipts = self
                .receipt
                .as_ref()
                .map(|receipt| {
                    // The orchestrator checkpoint receipt is transient: only a guarded run
                    // writes one, and consumption removes it. Archive still includes a present one.
                    vec![
                        receipt.clone(),
                        receipt.with_file_name("pipeline-handback-check.receipt.md"),
                    ]
                })
                .unwrap_or_default();
            self.publish("transition", json!({"request":self.request,"before":self.before["state"],"after":after["state"],
                "before_read":self.before,"after_read":after,"before_revision":self.before["state"]["revision"],"after_revision":after["state"]["revision"],
                "task_cursor":{"before":self.before["state"]["task_id"],"after":after["state"]["task_id"]},
                "required_receipts":required_receipts,
                "allowed_files":self.request.get("allowed_files").cloned().unwrap_or_else(|| json!([])),"actual_change_summary":{"coordinator_changed":self.before != after,"before":self.changes_before,"after":working_tree_changes(&self.worktree)},
                "invariants":self.invariants,"run_association":association,"exit_code":exit as i32,"duration_ms":self.started.elapsed().as_millis(),"detail":detail}))?;
            end(&self.common, &self.operation, "completed", None, None)
        })();
        if let Err(error) = result {
            eprintln!("pipeline evidence capture failed: {error}");
        }
    }
}

pub(crate) fn pipeline_operation(
    common: &Path,
    receipt: &Path,
    run: &str,
) -> Result<Option<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut active = Vec::new();
    for record in entries(&store, run)? {
        if record.source_kind == "operation-begin" && record.phase == "pipeline" {
            let entry = entry_id(&record.operation_id)?;
            match store.read(&entry, &format!("{}-end", record.operation_id)) {
                Ok(_) => {}
                Err(StoreError::NotFound(_)) => active.push(record.operation_id),
                Err(error) => return Err(error.into()),
            }
        }
    }
    active.sort();
    active.dedup();
    if active.len() > 1 {
        return Err(CaptureError(format!(
            "multiple pipeline operations for {}",
            receipt.display()
        )));
    }
    Ok(active.pop())
}

/// Ends the one unfinished pipeline operation of a run and returns its identity. `None` records
/// completion. A run without an unfinished operation records nothing.
fn end_pipeline_operation(
    common: &Path,
    receipt: &Path,
    run: &str,
    stop: Option<&str>,
) -> Result<Option<String>, CaptureError> {
    let Some(operation) = pipeline_operation(common, receipt, run)? else {
        return Ok(None);
    };
    let status = if stop.is_some() {
        "stopped"
    } else {
        "completed"
    };
    end(common, &operation, status, None, stop)?;
    Ok(Some(operation))
}

fn scope_entry(receipt: &Path) -> String {
    let scope = receipt.parent().unwrap_or(Path::new("."));
    let scope = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
    format!(
        "entry-scope-{}",
        &digest_bytes(scope.to_string_lossy().as_bytes())[..24]
    )
}

/// Event identity of one run generation at a receipt location. The first generation keeps the
/// identity that earlier binaries wrote.
fn generation_id(generation: usize) -> String {
    match generation {
        1 => "run-association".into(),
        _ => format!("run-association-{generation}"),
    }
}

/// Every run association of one receipt location, oldest generation first.
fn run_generations(
    store: &EvidenceStore,
    receipt: &Path,
) -> Result<Vec<EvidenceRecord>, CaptureError> {
    let entry = scope_entry(receipt);
    let mut generations = Vec::new();
    loop {
        match store.read(&entry, &generation_id(generations.len() + 1)) {
            Ok(record) if record.content["run_id"].is_string() => generations.push(record),
            Ok(_) => return Err(CaptureError("malformed association".into())),
            Err(StoreError::NotFound(_)) => return Ok(generations),
            Err(error) => return Err(error.into()),
        }
    }
}

/// The association of exactly `run` at one receipt location, current or earlier. It never
/// answers with another generation.
pub(crate) fn lookup_run_generation(
    common: &Path,
    receipt: &Path,
    run: &str,
) -> Result<Option<EvidenceRecord>, CaptureError> {
    Ok(run_generations(&EvidenceStore::open(common)?, receipt)?
        .into_iter()
        .find(|record| record.content["run_id"].as_str() == Some(run)))
}

/// Resolves the run of the current generation at a receipt location.
pub(crate) fn resolve_run(common: &Path, receipt: &Path) -> RunAssociation {
    fn resolve(common: &Path, receipt: &Path) -> Result<RunAssociation, CaptureError> {
        let store = EvidenceStore::open(common)?;
        let associated = run_generations(&store, receipt)?
            .pop()
            .and_then(|record| record.content["run_id"].as_str().map(str::to_owned));
        // A retired current generation leaves the location free for a new run.
        if let Some(run) = associated.as_deref() {
            if retired_record(&store, run)?.is_some() {
                return Ok(RunAssociation::None);
            }
        }
        let text = match fs::read_to_string(receipt) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let receipt_run = text
            .as_deref()
            .map(|text| receipt_field(text, "run_id"))
            .transpose()
            .map_err(CaptureError)?
            .flatten();
        if associated
            .as_deref()
            .into_iter()
            .chain(receipt_run)
            .any(|id| {
                id.is_empty()
                    || !id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        {
            return Ok(RunAssociation::Unknown);
        }
        let coordinator = receipt
            .parent()
            .unwrap_or(Path::new("."))
            .join("coordinator.json");
        let coordinator_run = match fs::read(coordinator) {
            Ok(bytes) => {
                let value: Value = serde_json::from_slice(&bytes)
                    .map_err(|error| CaptureError(error.to_string()))?;
                Some(
                    value["accounting_run"]["run_id"]
                        .as_str()
                        .ok_or_else(|| CaptureError("missing coordinator run".into()))?
                        .to_owned(),
                )
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        // Files that still name a retired run are leftovers and do not bind the location.
        let receipt_run = unretired(&store, receipt_run)?;
        let coordinator_run = unretired(&store, coordinator_run.as_deref())?;
        let run = associated.as_deref().or(receipt_run);
        if let Some(run) = run {
            if receipt_run.is_some_and(|other| other != run)
                || coordinator_run.is_some_and(|other| other != run)
            {
                return Ok(RunAssociation::Unknown);
            }
            Ok(RunAssociation::Bound(run.to_owned()))
        } else if coordinator_run.is_some() {
            Ok(RunAssociation::Unknown)
        } else {
            Ok(RunAssociation::None)
        }
    }
    resolve(common, receipt).unwrap_or(RunAssociation::Unknown)
}

pub(crate) fn associate_run(
    common: &Path,
    receipt: &Path,
    run: &str,
    operation: &str,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    let _lock = lock(common)?;
    refuse_retired_run(common, run)?;
    // A run that already has an association keeps it and does not become current again.
    if lookup_run_generation(common, receipt, run)?.is_some() {
        return Ok(());
    }
    let generation = run_generations(&store, receipt)?.len() + 1;
    store.publish(&event(
        &scope_entry(receipt),
        operation,
        &generation_id(generation),
        "pipeline",
        "run-association",
        json!({"run_id":run}),
    ))?;
    Ok(())
}

/// Event identity of the terminal record in the evidence entry of its run.
const TERMINAL_EVENT: &str = "pipeline-terminal";

fn retired_record(
    store: &EvidenceStore,
    run: &str,
) -> Result<Option<EvidenceRecord>, CaptureError> {
    match store.read(run, TERMINAL_EVENT) {
        Ok(record) => Ok(Some(record)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Keeps `run` only when it has no terminal record.
fn unretired<'a>(
    store: &EvidenceStore,
    run: Option<&'a str>,
) -> Result<Option<&'a str>, CaptureError> {
    match run {
        Some(id) if retired_record(store, id)?.is_some() => Ok(None),
        run => Ok(run),
    }
}

/// Refuses work on a run that has a terminal record. A writer calls it while it holds the
/// operation lock.
pub(crate) fn refuse_retired_run(common: &Path, run: &str) -> Result<(), CaptureError> {
    if retired_record(&EvidenceStore::open(common)?, run)?.is_some() {
        return Err(archive_error("Closed: pipeline run is retired"));
    }
    Ok(())
}

/// The run that coordinator or documentation state bytes account to.
fn coordinator_run(bytes: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(bytes).ok()?["accounting_run"]["run_id"]
        .as_str()
        .map(str::to_owned)
}

/// Takes the operation lock for a write to the state file of `run` and refuses a retired run.
/// The caller keeps the returned lock until the write ends. A state file that names no run, or
/// that is outside a Git worktree, has no terminal record to check.
pub(crate) fn guard_run_state(
    state: &Path,
    run: Option<&str>,
) -> Result<Option<fs::File>, CaptureError> {
    let recorded = fs::read(state)
        .ok()
        .and_then(|bytes| coordinator_run(&bytes));
    let Some(run) = run.or(recorded.as_deref()) else {
        return Ok(None);
    };
    let state = std::path::absolute(state)?;
    let Some(root) = state
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
    else {
        return Ok(None);
    };
    let common = super::usage::git_common_dir_in(root).map_err(CaptureError)?;
    let held = lock(&common)?;
    refuse_retired_run(&common, run)?;
    Ok(Some(held))
}

/// Guards one coordinator or documentation state write. The new bytes name the run, so a new run
/// can replace the state of a retired one.
pub(crate) fn guard_state_write(
    state: &Path,
    bytes: &[u8],
) -> Result<Option<fs::File>, CaptureError> {
    if !state
        .file_name()
        .is_some_and(|name| name == "coordinator.json" || name == "documentation-state.json")
    {
        return Ok(None);
    }
    match coordinator_run(bytes) {
        Some(run) => guard_run_state(state, Some(&run)),
        None => Ok(None),
    }
}

/// Writes documentation state for `run`, which that state usually does not record.
pub(crate) fn write_documentation_state(
    state: &Path,
    bytes: &[u8],
    run: &str,
) -> Result<(), String> {
    // State that records its own run is guarded by the write itself, which takes the same lock.
    let _held = match coordinator_run(bytes) {
        Some(_) => None,
        None => guard_run_state(state, Some(run)).map_err(|error| error.to_string())?,
    };
    super::pipeline_driver::atomic_write(state, bytes).map_err(|error| error.to_string())
}

/// Guards a projection journal write of the run that the coordinator beside the journal records.
pub(crate) fn guard_run_journal(journal: &Path) -> Result<Option<fs::File>, String> {
    guard_run_state(&journal.with_file_name("coordinator.json"), None)
        .map_err(|error| error.to_string())
}

/// Recovers a projection journal unless its run is retired.
pub(crate) fn recover_run_journal(journal: &Path) -> Result<(), String> {
    let _held = guard_run_journal(journal)?;
    pipeline::projection_journal::recover(journal)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Saves the immutable terminal record of one run, with its end time and evidence cutoff, and
/// closes the run. A verified goal also stores the handoff that stays after cleanup. A repeated
/// call keeps the first record.
pub(crate) fn record_pipeline_terminal(
    worktree: &Path,
    prompt: &Path,
    run: &str,
    outcome: &str,
) -> Result<Value, CaptureError> {
    let root = worktree.canonicalize()?;
    let common = super::usage::git_common_dir_in(&root)
        .map_err(CaptureError)?
        .canonicalize()?;
    let scope = super::dispatch::resolve_scope(prompt).map_err(CaptureError)?;
    let directory = root.join(".dev/pipeline").join(&scope);
    let store = EvidenceStore::open(&common)?;
    let _operation = lock(&common)?;
    let content = match retired_record(&store, run)? {
        Some(record) => {
            if record.content["source_worktree"] != json!(root)
                || record.content["plan_scope"] != json!(scope)
                || record.content["outcome"] != json!(outcome)
            {
                return Err(archive_error("terminal record of this run differs"));
            }
            record.content
        }
        None => {
            if lookup_run_generation(&common, &directory.join("preflight.receipt.md"), run)?
                .is_none()
            {
                return Err(archive_error("run has no association at this scope"));
            }
            let _revision = super::pipeline_driver::EntryLock::acquire(
                directory.join(".coordinator-revision-lock"),
            )
            .map_err(|error| {
                archive_error(format!("coordinator revision lock unavailable: {error}"))
            })?;
            let handoff = (outcome == "goal-verified")
                .then(|| terminal_handoff(&root, &directory, &scope, run))
                .transpose()?;
            let ended = now();
            let content = json!({"run_id":run,"plan_scope":scope,"source_worktree":root,
                "outcome":outcome,"end_unix_ms":ended,"cutoff_unix_ms":ended,"handoff":handoff});
            let operation = format!("op-{}", &digest_bytes(run.as_bytes())[..16]);
            let mut record = event(
                run,
                &operation,
                TERMINAL_EVENT,
                "pipeline",
                TERMINAL_EVENT,
                content,
            );
            record.recorded_at_unix_ms = ended;
            store.publish(&record)?;
            record.content
        }
    };
    write_terminal_marker(&common, &root, run, &scope)?;
    Ok(content)
}

/// The closure marker of one retired run. Its file identity includes the boundary, so it never
/// replaces the marker that a finalize boundary writes for the same run and scope.
fn write_terminal_marker(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<(), CaptureError> {
    let marker = archive_root(common).join("closures").join(format!(
        "{}.json",
        digest_bytes(&archive_json(&json!([root, run, scope, TERMINAL_EVENT]))?)
    ));
    check_archive_path(&marker)?;
    if marker.try_exists()? {
        return Ok(());
    }
    if let Some(parent) = marker.parent() {
        fs::create_dir_all(parent)?;
    }
    archive_replace(
        &marker,
        &archive_json(&json!({"source_worktree":root,"run_id":run,"scope":scope,
            "boundary":TERMINAL_EVENT}))?,
    )
}

/// Verifies the coordinator and both receipts of a verified goal on their original bytes, without
/// taking a lock, and returns the minimal handoff with their redacted bytes.
fn terminal_handoff(
    root: &Path,
    directory: &Path,
    scope: &str,
    run: &str,
) -> Result<Value, CaptureError> {
    let coordinator_path = directory.join("coordinator.json");
    let coordinator = match fs::read(&coordinator_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let state = coordinator
        .as_deref()
        .map(serde_json::from_slice::<pipeline::coordinator::CoordinatorState>)
        .transpose()
        .map_err(|error| archive_error(format!("coordinator malformed: {error}")))?;
    if state.as_ref().is_some_and(|state| {
        state.plan_scope != scope
            || state
                .accounting_run
                .as_ref()
                .is_some_and(|accounting| accounting.run_id != run)
    }) {
        return Err(archive_error("coordinator scope or run mismatch"));
    }
    let preflight_path = directory.join("preflight.receipt.md");
    let preflight = fs::read(&preflight_path)?;
    let handback_path = directory.join("pipeline-handback-check.receipt.md");
    let handback = fs::read(&handback_path)?;
    let text = |bytes: &[u8]| {
        String::from_utf8(bytes.to_vec()).map_err(|_| archive_error("receipt is not text"))
    };
    let preflight_text = text(&preflight)?;
    let handback_text = text(&handback)?;
    let field = |source: &str, name: &str| {
        receipt_field(source, name)
            .map(|value| value.map(str::to_owned))
            .map_err(CaptureError)
    };
    verified_terminal_envelope(&preflight_text, root, scope, state.as_ref())?;
    let envelope = verified_terminal_envelope(&handback_text, root, scope, state.as_ref())?;
    if field(&preflight_text, "run_id")?.as_deref() != Some(run) {
        return Err(archive_error("preflight receipt run mismatch"));
    }
    if field(&handback_text, "decision")?.as_deref() != Some("goal-verified") {
        return Err(archive_error("handback receipt is not goal-verified"));
    }
    let head = std::process::Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()?;
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    if head.is_empty() || field(&handback_text, "head")?.as_deref() != Some(head.as_str()) {
        return Err(archive_error("handback receipt commit mismatch"));
    }
    let guarded = state.as_ref().is_some_and(|state| {
        state
            .activation_digest
            .as_deref()
            .is_some_and(|digest| !digest.trim().is_empty())
    });
    if guarded && !envelope.binding_scope.starts_with("coordinator:") {
        return Err(archive_error("guarded run needs a coordinator receipt"));
    }
    if envelope.binding_scope.starts_with("coordinator:") {
        let state = state
            .as_ref()
            .ok_or_else(|| archive_error("coordinator unavailable"))?;
        let commit = state
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.commit.as_deref())
            .unwrap_or("none");
        if field(&handback_text, "coordinator_revision")? != Some(state.revision.to_string())
            || field(&handback_text, "coordinator_commit")?.as_deref() != Some(commit)
        {
            return Err(archive_error("handback receipt coordinator mismatch"));
        }
    }
    let sealed = |path: &Path, bytes: &[u8]| -> Result<Value, CaptureError> {
        let source = archived_source(SourceClass::Live, path, bytes)?;
        Ok(
            json!({"path":source.path,"original_sha256":source.original_sha256,
            "original_length":source.original_length,"redacted_sha256":source.archived_sha256,
            "redacted":source.content}),
        )
    };
    Ok(
        json!({"run_id":run,"plan_scope":scope,"source_worktree":root,"head":head,
        "binding_scope":envelope.binding_scope,
        "execution_binding_sha256":envelope.execution_binding_sha256,
        "executable_path":envelope.executable_path,
        "executable_sha256":envelope.executable_sha256,
        "coordinator_revision":state.as_ref().map(|state| state.revision),
        "coordinator":coordinator.as_deref().map(|bytes| sealed(&coordinator_path, bytes)).transpose()?,
        "preflight":sealed(&preflight_path, &preflight)?,
        "handback":sealed(&handback_path, &handback)?}),
    )
}

/// A receipt envelope that agrees with its executable, this worktree, and the coordinator.
fn verified_terminal_envelope(
    text: &str,
    root: &Path,
    scope: &str,
    state: Option<&pipeline::coordinator::CoordinatorState>,
) -> Result<super::finalize_check::ReceiptEnvelope, CaptureError> {
    let envelope = super::finalize_check::parse_receipt_envelope(text).map_err(CaptureError)?;
    let executable_sha256 = digest_bytes(&fs::read(&envelope.executable_path)?);
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: envelope.binding_scope.clone(),
        worktree_root: super::pipeline_execution::binding_path_text(root),
        executable_path: envelope.executable_path.clone(),
        executable_sha256,
    };
    if binding.executable_sha256 != envelope.executable_sha256
        || binding
            .digest()
            .map_err(|error| archive_error(error.to_string()))?
            != envelope.execution_binding_sha256
    {
        return Err(archive_error("receipt execution binding mismatch"));
    }
    if envelope.binding_scope.starts_with("coordinator:") {
        let path = root
            .join(".dev/pipeline")
            .join(scope)
            .join("coordinator.json")
            .canonicalize()?
            .to_string_lossy()
            .replace('\\', "/");
        if envelope.binding_scope != format!("coordinator:{scope}")
            || envelope.coordinator_path.as_deref() != Some(path.as_str())
            || state.and_then(|state| state.execution_binding.as_ref()) != Some(&binding)
        {
            return Err(archive_error("receipt coordinator binding mismatch"));
        }
    }
    Ok(envelope)
}

/// What one ordinary preflight leaves in the evidence entry of its observation.
pub(crate) struct EntryNote {
    /// `preflight` or `precondition-refusal`.
    pub kind: &'static str,
    pub prompt_sha256: String,
    /// Root of the bounded repair chain that this attempt continues.
    pub root: Option<String>,
    pub evidence: Value,
}

/// Refuses `root` unless it is an open, unbound refusal chain of this worktree and plan scope.
pub(crate) fn check_entry_parent(
    common: &Path,
    worktree: &Path,
    plan_scope: &str,
    root: &str,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    let _lock = lock(common)?;
    verify_entry_parent(&store, &fs::canonicalize(worktree)?, plan_scope, root)
}

fn verify_entry_parent(
    store: &EvidenceStore,
    worktree: &Path,
    plan_scope: &str,
    root: &str,
) -> Result<(), CaptureError> {
    let refuse = |why: &str| Err(CaptureError(format!("entry operation {root} {why}")));
    let Ok(entry) = entry_id(root) else {
        return refuse("is not an operation id");
    };
    let record = match store.read(&entry, &format!("{root}-preflight-entry")) {
        Ok(record) => record,
        Err(StoreError::NotFound(_)) => return refuse("has no recorded preflight entry"),
        Err(error) => return Err(error.into()),
    };
    let content = &record.content;
    if retired_record(store, &entry)?.is_some() {
        return refuse("is closed");
    }
    if !content["root"].is_null() {
        return refuse("is not the root of its chain");
    }
    if content["worktree"].as_str() != Some(worktree.to_string_lossy().as_ref())
        || content["plan_scope"].as_str() != Some(plan_scope)
    {
        return refuse("belongs to another worktree or plan scope");
    }
    match store.read(&entry, "entry-bound") {
        Ok(_) => return refuse("is already bound to a run"),
        Err(StoreError::NotFound(_)) => {}
        Err(error) => return Err(error.into()),
    }
    if !content["run_id"].is_null() {
        return refuse("is already bound to a run");
    }
    if content["outcome"].as_str() != Some("refused") {
        return refuse("is not a refusal");
    }
    Ok(())
}

impl PipelineObservation {
    /// Ends the observation like `finish`, then records the preflight entry and returns its
    /// operation id. A passing attempt of a repair chain links the whole chain to its run.
    pub(crate) fn finish_entry(
        self,
        exit: gal_engine::ExitCode,
        detail: Value,
        note: EntryNote,
    ) -> Result<String, CaptureError> {
        let common = self.common.clone();
        let operation = self.operation.clone();
        let plan_scope = self.plan_scope.clone();
        let worktree = fs::canonicalize(&self.worktree)?;
        let run = match &self.run {
            RunAssociation::Bound(run) => Some(run.clone()),
            _ => None,
        };
        self.finish(exit, detail);
        let store = EvidenceStore::open(&common)?;
        let entry = entry_id(&operation)?;
        // The end record is the last one `finish` writes.
        store.read(&entry, &format!("{operation}-end"))?;
        let _lock = lock(&common)?;
        if let Some(root) = &note.root {
            let scope = plan_scope.as_deref().unwrap_or_default();
            verify_entry_parent(&store, &worktree, scope, root)?;
        }
        let passed = exit == gal_engine::ExitCode::Success;
        store.publish(&event(
            &entry,
            &operation,
            &format!("{operation}-preflight-entry"),
            "pipeline",
            "preflight-entry",
            json!({"kind":note.kind,"outcome":if passed { "pass" } else { "refused" },
                "worktree":worktree.to_string_lossy(),"plan_scope":plan_scope,
                "prompt_sha256":note.prompt_sha256,"root":note.root,"run_id":run,
                "evidence":note.evidence}),
        ))?;
        let Some(root) = note.root else {
            return Ok(operation);
        };
        let parent = entry_id(&root)?;
        let sequence = store.read(&entry, &operation)?.content["sequence"].clone();
        store.publish(&event(
            &parent,
            &operation,
            &format!("{operation}-entry-attempt"),
            "pipeline",
            "entry-attempt",
            json!({"root":root,"attempt":operation,"sequence":sequence}),
        ))?;
        let Some(run) = run.filter(|_| passed) else {
            return Ok(operation);
        };
        let mut attempts: Vec<(u64, String)> = entries(&store, &parent)?
            .into_iter()
            .filter(|record| record.source_kind == "entry-attempt")
            .map(|record| {
                (
                    record.content["sequence"].as_u64().unwrap_or_default(),
                    record.operation_id,
                )
            })
            .collect();
        attempts.sort();
        let members: Vec<&str> = std::iter::once(root.as_str())
            .chain(attempts.iter().map(|(_, attempt)| attempt.as_str()))
            .collect();
        // The run record comes first: a chain marked bound always has its members listed.
        store.publish(&event(
            &run,
            &operation,
            &format!("{root}-entry-chain"),
            "pipeline",
            "entry-chain",
            json!({"root":root,"members":members}),
        ))?;
        store.publish(&event(
            &parent,
            &operation,
            "entry-bound",
            "pipeline",
            "entry-bound",
            json!({"run_id":run}),
        ))?;
        Ok(operation)
    }
}

/// The one execution that an archive belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArchiveIdentity {
    Run(String),
    /// Root operation of a preflight refusal chain that never bound a run.
    Entry(String),
}

impl ArchiveIdentity {
    fn kind_and_id(&self) -> (&'static str, &str) {
        match self {
            Self::Run(run) => ("run", run),
            Self::Entry(operation) => ("entry", operation),
        }
    }

    fn evidence_scope(&self) -> Result<String, CaptureError> {
        match self {
            Self::Run(run) => {
                correction_store_id(&json!(run))?;
                Ok(run.clone())
            }
            Self::Entry(operation) => entry_id(operation),
        }
    }
}

/// One verified archive file.
#[derive(Debug)]
pub(crate) struct RunArchive {
    pub path: PathBuf,
    pub sha256: String,
}

const SELECTION_EVENT: &str = "archive-selection";
const RUN_ARCHIVE_SCHEMA: u32 = 1;
const RUN_ARCHIVE_MANIFEST: &str = "manifest.json";
const RUN_ARCHIVE_SUMMARY: &str = "summary.md";
const SNAPSHOT_KEYS: [&str; 2] = ["source_snapshot", "prompt_snapshot"];

fn run_archive_git(root: &Path, args: &[&str]) -> Result<Vec<u8>, CaptureError> {
    cleanup_git(root, args)
        .ok_or_else(|| archive_error(format!("git {} failed", args.first().unwrap_or(&""))))
}

fn run_archive_git_line(root: &Path, args: &[&str]) -> Result<String, CaptureError> {
    Ok(String::from_utf8_lossy(&run_archive_git(root, args)?)
        .trim()
        .to_owned())
}

/// The primary checkout of the repository that `common` belongs to. A candidate counts only when
/// Git reports it as its own top level with `common` as its Git directory, so a linked worktree,
/// the Git data directory and an unknown separate Git directory are never accepted.
pub(crate) fn primary_checkout_root(
    worktree: &Path,
    common: &Path,
) -> Result<PathBuf, CaptureError> {
    let common = common.canonicalize()?;
    let mut candidates = vec![worktree.to_path_buf()];
    if let Some(configured) = cleanup_git(&common, &["config", "--local", "--get", "core.worktree"])
    {
        candidates.push(common.join(String::from_utf8_lossy(&configured).trim()));
    }
    if common.file_name().is_some_and(|name| name == ".git") {
        candidates.extend(common.parent().map(Path::to_path_buf));
    }
    let mut verified = BTreeSet::new();
    for candidate in candidates {
        let Ok(candidate) = candidate.canonicalize() else {
            continue;
        };
        let reported = |flag: &str| {
            let bytes = cleanup_git(&candidate, &["rev-parse", flag])?;
            candidate
                .join(String::from_utf8_lossy(&bytes).trim())
                .canonicalize()
                .ok()
        };
        if reported("--show-toplevel").as_ref() == Some(&candidate)
            && reported("--git-dir").as_ref() == Some(&common)
        {
            verified.insert(candidate);
        }
    }
    match (verified.pop_first(), verified.is_empty()) {
        (Some(root), true) => Ok(root),
        _ => Err(archive_error(format!(
            "primary checkout path is unverified for {}",
            common.display()
        ))),
    }
}

/// Refs that keep a commit alive after the source worktree and its run records are gone. A run
/// often loses its own feature branch, so only the integration branch that the plan declares, its
/// remote copies and the tags count. The run records name no branch of their own.
fn durable_refs(root: &Path, scope: &str) -> Result<Vec<String>, CaptureError> {
    let declared = fs::read_to_string(root.join(".dev/plans").join(format!("{scope}.prompt.md")))
        .ok()
        .and_then(|text| super::integration_branch::declared(&text).ok())
        .unwrap_or_else(|| super::integration_branch::DEFAULT_BRANCH.to_owned());
    let mut patterns = vec!["refs/tags".to_owned()];
    // A branch name with a glob character or a leading dash selects nothing.
    if !declared.starts_with('-') && !declared.contains(['*', '?', '[', '\\']) {
        patterns.push(format!("refs/heads/{declared}"));
        patterns.push(format!("refs/remotes/*/{declared}"));
    }
    let mut args = vec!["for-each-ref", "--format=%(refname)"];
    args.extend(patterns.iter().map(String::as_str));
    Ok(run_archive_git_line(root, &args)?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// A commit on a durable ref that holds exactly these bytes at `relative`, with the blob id.
fn durable_version(
    root: &Path,
    refs: &[String],
    relative: &str,
    sha256: &str,
) -> Result<Option<(String, String)>, CaptureError> {
    if refs.is_empty() {
        return Ok(None);
    }
    let pathspec = format!(":(literal){relative}");
    let mut args = vec!["log", "--full-history", "--format=%H"];
    args.extend(refs.iter().map(String::as_str));
    args.extend(["--", pathspec.as_str()]);
    for commit in run_archive_git_line(root, &args)?.lines() {
        let object = format!("{commit}:{relative}");
        if cleanup_git(root, &["cat-file", "blob", &object])
            .is_some_and(|bytes| digest_bytes(&bytes) == sha256)
        {
            let blob = run_archive_git_line(root, &["rev-parse", &object])?;
            return Ok(Some((commit.to_owned(), blob)));
        }
    }
    Ok(None)
}

fn run_archive_diff(root: &Path, base: &str, end: &str) -> Result<Vec<u8>, CaptureError> {
    run_archive_git(
        root,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &format!("{base}..{end}"),
        ],
    )
}

/// A record without its embedded plan and prompt bodies. Each body is listed as a version.
fn strip_snapshots(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                match value.as_str() {
                    Some(text) if SNAPSHOT_KEYS.contains(&key.as_str()) => {
                        *value = json!({"version_sha256":digest_bytes(text.as_bytes())});
                    }
                    _ => strip_snapshots(value),
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(strip_snapshots),
        _ => {}
    }
}

fn snapshot_texts<'a>(value: &'a Value, found: &mut Vec<(String, &'a str)>, pointer: &str) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match value.as_str() {
                    Some(text) if SNAPSHOT_KEYS.contains(&key.as_str()) => {
                        found.push((child, text));
                    }
                    _ => snapshot_texts(value, found, &child),
                }
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                snapshot_texts(value, found, &format!("{pointer}/{index}"));
            }
        }
        _ => {}
    }
}

/// The unredacted bytes that one saved recipe stands for. A retry reads them again.
fn recipe_bytes(common: &Path, root: &Path, recipe: &Value) -> Result<Vec<u8>, CaptureError> {
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| archive_error("malformed archive recipe"))
    };
    if let Some(inline) = recipe["inline"].as_str() {
        return Ok(inline.as_bytes().to_vec());
    }
    if let Some(path) = recipe["file"].as_str() {
        let path = Path::new(path);
        check_archive_path(path)?;
        return fs::read(path).map_err(|error| {
            archive_error(format!(
                "missing required source: {}: {error}",
                path.display()
            ))
        });
    }
    if recipe["record"].is_array() || recipe["snapshot"].is_array() {
        let snapshot = recipe["snapshot"].is_array();
        let parts = &recipe[if snapshot { "snapshot" } else { "record" }];
        let record = EvidenceStore::open(common)?.read(&text(&parts[0])?, &text(&parts[1])?)?;
        let mut value =
            serde_json::to_value(&record).map_err(|error| archive_error(error.to_string()))?;
        if snapshot {
            return value
                .pointer(&text(&parts[2])?)
                .and_then(Value::as_str)
                .map(|body| body.as_bytes().to_vec())
                .ok_or_else(|| archive_error("missing recorded snapshot"));
        }
        strip_snapshots(&mut value);
        return serde_json::to_vec_pretty(&value).map_err(|error| archive_error(error.to_string()));
    }
    if recipe["diff"].is_array() {
        let parts = &recipe["diff"];
        return run_archive_diff(root, &text(&parts[0])?, &text(&parts[1])?);
    }
    if let Some(object) = recipe["blob"].as_str() {
        return run_archive_git(root, &["cat-file", "blob", object]);
    }
    Err(archive_error("malformed archive recipe"))
}

/// Items of one archive while they are collected. Equal packaged bytes are stored once, and each
/// origin keeps its own entry.
struct ArchiveItems<'a> {
    common: &'a Path,
    root: &'a Path,
    items: BTreeMap<String, Value>,
}

impl ArchiveItems<'_> {
    fn add_archive_item(
        &mut self,
        name: Option<String>,
        label: &str,
        membership: &str,
        recipe: Value,
    ) -> Result<String, CaptureError> {
        let raw = recipe_bytes(self.common, self.root, &recipe)?;
        let sealed = archived_source(SourceClass::Live, Path::new(label), &raw)?;
        let body = sealed.content.unwrap_or_default().into_bytes();
        let sha256 = digest_bytes(&body);
        let origin = json!({"source":label,"membership":membership,
            "original_sha256":sealed.original_sha256,"original_length":sealed.original_length,
            "recipe":recipe});
        let name = match name {
            Some(name) => name,
            None => {
                let existing = self.items.iter().find(|(name, item)| {
                    name.starts_with("files/") && item["sha256"] == sha256.as_str()
                });
                match existing {
                    Some((name, _)) => name.clone(),
                    None => format!(
                        "files/{}-{}",
                        &sha256[..16],
                        run_archive_name_part(label.rsplit(['/', '\\']).next().unwrap_or(label))
                    ),
                }
            }
        };
        let item = self
            .items
            .entry(name.clone())
            .or_insert_with(|| json!({"sha256":sha256,"length":body.len(),"origins":[]}));
        if item["sha256"] != sha256.as_str() {
            return Err(archive_error(format!("two sources share the name {name}")));
        }
        if let Some(origins) = item["origins"].as_array_mut() {
            if !origins.contains(&origin) {
                origins.push(origin);
            }
        }
        Ok(name)
    }
}

/// An in-package name for a source: relative to the worktree, or only the file name outside it.
fn run_archive_label(root: &Path, path: &Path) -> String {
    match comparable_path(path).strip_prefix(comparable_path(root)) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) if path.is_relative() => path.to_string_lossy().replace('\\', "/"),
        Err(_) => format!(
            "external:{}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
    }
}

/// A file name part that is safe on every platform.
fn run_archive_name_part(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') => c,
            _ => '-',
        })
        .take(80)
        .collect()
}

/// Whether a path below a run scope is never evidence: lock nodes, caches, build directories,
/// test evidence indexes and nested checkouts.
fn excluded_run_source(root: &Path, path: &Path) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let names: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if names.iter().any(|name| {
        matches!(
            name.as_str(),
            ".operation-custody"
                | ".coordinator-revision-lock"
                | ".lock"
                | "cache"
                | ".cache"
                | "node_modules"
                | "target"
                | "test-evidence"
        ) || name.starts_with("cargo-target")
    }) {
        return true;
    }
    path.ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor.starts_with(root) && *ancestor != root)
        .any(|ancestor| ancestor.join(".git").exists())
}

fn run_scope_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeSet<PathBuf>,
) -> Result<(), CaptureError> {
    check_archive_path(directory)?;
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in listing {
        let path = entry?.path();
        if excluded_run_source(root, &path) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if linked_metadata(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if !path.join(".git").exists() {
                run_scope_files(root, &path, files)?;
            }
        } else {
            files.insert(path);
        }
    }
    Ok(())
}

/// One recorded or current version of a plan or prompt.
struct PlanVersion {
    path: PathBuf,
    sha256: String,
    /// Where the bytes still exist outside durable history.
    recipe: Option<Value>,
}

/// Observation records name the receipts that a preflight or handback is expected to write. A
/// refused execution may never write one, so an absent expectation is a gap, not a lost source.
fn drop_unwritten_receipts(
    root: &Path,
    record: &EvidenceRecord,
    content: &mut Value,
    gaps: &mut BTreeSet<String>,
) {
    if !matches!(
        record.source_kind.as_str(),
        "verification-expected" | "transition"
    ) {
        return;
    }
    let mut written = |path: &Value| {
        let Some(path) = path.as_str().filter(|path| !path.is_empty()) else {
            return true;
        };
        if root.join(path).exists() {
            return true;
        }
        gaps.insert(format!(
            "expected receipt was never written: {}",
            run_archive_label(root, Path::new(path))
        ));
        false
    };
    let Some(fields) = content.as_object_mut() else {
        return;
    };
    if fields
        .get("receipt_path")
        .is_some_and(|path| !written(path))
    {
        fields.remove("receipt_path");
    }
    if let Some(Value::Array(paths)) = fields.get_mut("required_receipts") {
        paths.retain(|path| written(path));
    }
}

/// Collects the fixed source set of one ended execution and the first metric results.
fn select_run_archive(
    common: &Path,
    root: &Path,
    identity: &ArchiveIdentity,
    terminal: &Value,
) -> Result<Value, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let (kind, id) = identity.kind_and_id();
    let evidence_scope = identity.evidence_scope()?;
    let number = |field: &str| {
        terminal[field]
            .as_u64()
            .ok_or_else(|| archive_error(format!("terminal record lacks {field}")))
    };
    let (end, cutoff) = (number("end_unix_ms")?, number("cutoff_unix_ms")?);
    let scope = terminal["plan_scope"]
        .as_str()
        .ok_or_else(|| archive_error("terminal record lacks plan_scope"))?;
    correction_store_id(&json!(scope))?;
    let mut items = ArchiveItems {
        common,
        root,
        items: BTreeMap::new(),
    };
    let mut gaps = BTreeSet::new();
    let receipt = root
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");

    // Evidence of this execution only: its own scope, its operations and its entry chain.
    let in_time = |record: &EvidenceRecord| {
        record.recorded_at_unix_ms <= cutoff && record.source_kind != SELECTION_EVENT
    };
    let mut records: BTreeMap<(String, String), (EvidenceRecord, &str)> = BTreeMap::new();
    let own: Vec<_> = entries(&store, &evidence_scope)?
        .into_iter()
        .filter(in_time)
        .collect();
    let mut operations: BTreeSet<String> = own
        .iter()
        .map(|record| record.operation_id.clone())
        .collect();
    for record in own
        .iter()
        .filter(|record| record.source_kind == "entry-chain")
    {
        let members = record.content["members"]
            .as_array()
            .ok_or_else(|| archive_error("malformed entry chain"))?;
        operations.extend(members.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    for record in own {
        records.insert(
            (evidence_scope.clone(), record.event_id.clone()),
            (record, "run"),
        );
    }
    let mut entry_scopes: BTreeSet<String> = operations
        .iter()
        .filter_map(|operation| entry_id(operation).ok())
        .collect();
    if kind == "run" {
        for directory in fs::read_dir(common.join("gal/evidence/v1"))? {
            let directory = directory?;
            let name = directory.file_name().to_string_lossy().into_owned();
            if name.starts_with("entry-")
                && !name.starts_with("entry-scope-")
                && directory.file_type()?.is_dir()
                && entries(&store, &name)?.iter().any(|record| {
                    record.source_kind == "operation-begin"
                        && record.content["run_id"].as_str() == Some(id)
                })
            {
                entry_scopes.insert(name);
            }
        }
        if let Some(association) = lookup_run_generation(common, &receipt, id)? {
            records.insert(
                (association.run_id.clone(), association.event_id.clone()),
                (association, "run"),
            );
        }
    }
    for entry in &entry_scopes {
        for record in entries(&store, entry)?.into_iter().filter(in_time) {
            records.insert((entry.clone(), record.event_id.clone()), (record, "run"));
        }
    }
    let frozen = match identity {
        ArchiveIdentity::Run(run) => Some(
            pipeline::report::freeze_inputs_at(common, run, cutoff)
                .map_err(|error| archive_error(error.to_string()))?,
        ),
        ArchiveIdentity::Entry(_) => None,
    };
    for source in frozen.iter().flat_map(|frozen| &frozen.scoped_evidence) {
        let key = (source.scope.clone(), source.event_id.clone());
        if source.membership == EvidenceMembership::Context && !records.contains_key(&key) {
            let record = store.read(&source.scope, &source.event_id)?;
            records.insert(key, (record, "context"));
        }
    }

    // Records, with the plan and prompt versions they name.
    let mut versions: Vec<PlanVersion> = Vec::new();
    let mut registered = BTreeSet::new();
    let mut embedded = HistoricalSources::new();
    let mut removed = RemovedSources {
        prior: None,
        referenced: BTreeMap::new(),
        origin: None,
    };
    let mut timeline = Vec::new();
    for ((record_scope, event_id), (record, membership)) in &records {
        let folder = if *membership == "context" {
            "context"
        } else {
            "records"
        };
        let name = format!(
            "{folder}/{}/{}.json",
            run_archive_name_part(record_scope),
            run_archive_name_part(event_id)
        );
        items.add_archive_item(
            Some(name.clone()),
            &format!("evidence:{record_scope}/{event_id}"),
            membership,
            json!({"record":[record_scope, event_id]}),
        )?;
        if *membership == "context" {
            continue;
        }
        timeline.push((record.recorded_at_unix_ms, name, record));
        let value =
            serde_json::to_value(record).map_err(|error| archive_error(error.to_string()))?;
        let mut snapshots = Vec::new();
        snapshot_texts(&value, &mut snapshots, "");
        let mut content = record.content.clone();
        if matches!(record.source_kind.as_str(), "run" | "criterion-manifest") {
            for field in ["source", "prompt"] {
                let (Some(path), Some(sha256)) = (
                    record.content[format!("{field}_path")]
                        .as_str()
                        .filter(|path| !path.is_empty()),
                    record.content[format!("{field}_sha256")].as_str(),
                ) else {
                    continue;
                };
                versions.push(PlanVersion {
                    path: root.join(path),
                    sha256: sha256.to_owned(),
                    recipe: None,
                });
                if let Some(fields) = content.as_object_mut() {
                    fields.remove(&format!("{field}_path"));
                }
            }
        }
        for (pointer, text) in snapshots {
            let sha256 = digest_bytes(text.as_bytes());
            let field = if pointer.ends_with("/source_snapshot") {
                "source"
            } else {
                "prompt"
            };
            let path = record.content[format!("{field}_path")]
                .as_str()
                .or_else(|| {
                    record.content["documentation_binding"][format!("{field}_path")].as_str()
                });
            let fallback = match field {
                "source" => format!(".dev/plans/{scope}.md"),
                _ => format!(".dev/plans/{scope}.prompt.md"),
            };
            versions.push(PlanVersion {
                path: root.join(path.unwrap_or(&fallback)),
                sha256,
                recipe: Some(json!({"snapshot":[record_scope, event_id, pointer]})),
            });
        }
        drop_unwritten_receipts(root, record, &mut content, &mut gaps);
        registered_archive_paths(
            &content,
            root,
            &mut registered,
            &mut embedded,
            &mut removed,
            None,
        )?;
    }

    // Usage records inside the cutoff.
    if let Some(frozen) = &frozen {
        let mut usage = BTreeSet::new();
        archive_files(
            &common.join("gal/usage/v1").join(id),
            &mut usage,
            true,
            None,
        )?;
        for path in usage {
            let (Some(record), Some(folder)) = (
                path.file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".record.json")),
                path.parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            if frozen.usage_evidence_ids.contains_key(record)
                || frozen.snapshot_ids.contains_key(record)
            {
                items.add_archive_item(
                    Some(format!(
                        "usage/{}/{}.json",
                        run_archive_name_part(folder),
                        run_archive_name_part(record)
                    )),
                    &format!("usage:{id}/{record}"),
                    "run",
                    json!({"file":path}),
                )?;
            }
        }
    }

    // Runtime files of the scope, then outputs that the records of this execution registered.
    let generations = run_generations(&store, &receipt)?;
    // The receipt of the last handback names no run. The latest generation owns it.
    let handback = generations
        .last()
        .filter(|record| record.content["run_id"].as_str() == Some(id))
        .map(|_| receipt.with_file_name("pipeline-handback-check.receipt.md"));
    let others: Vec<String> = generations
        .iter()
        .filter_map(|record| record.content["run_id"].as_str())
        .filter(|run| *run != id)
        .map(str::to_owned)
        .collect();
    let own_run = (kind == "run").then_some(id);
    let mut files = BTreeSet::new();
    if own_run.is_some() {
        run_scope_files(root, &root.join(".dev/pipeline").join(scope), &mut files)?;
    }
    files.extend(registered.iter().cloned());
    let plans = root.join(".dev/plans");
    let mut pending: Vec<PathBuf> = files.into_iter().collect();
    let mut inspected = BTreeSet::new();
    // Snapshots and specs that a proven host close may have removed.
    let mut host_removed = BTreeSet::new();
    while let Some(path) = pending.pop() {
        if !inspected.insert(path.clone())
            || path.starts_with(&plans)
            || path.starts_with(common)
            || excluded_run_source(root, &path)
        {
            continue;
        }
        // A recorded receipt text stays in its record when its file is gone.
        if !path.exists() && embedded.keys().any(|(known, _)| *known == path) {
            continue;
        }
        if !path.exists() && host_removed.contains(&path) {
            gaps.insert(format!(
                "removed by the host close: {}",
                run_archive_label(root, &path)
            ));
            continue;
        }
        let raw = recipe_bytes(common, root, &json!({"file":path}))?;
        let text = String::from_utf8_lossy(&raw);
        let label = run_archive_label(root, &path);
        let names_own = own_run.is_some_and(|run| text.contains(run));
        let foreign = !names_own && others.iter().any(|run| text.contains(run.as_str()));
        let unattributed = !names_own
            && !others.is_empty()
            && !registered.contains(&path)
            && handback.as_ref() != Some(&path);
        if foreign || unattributed {
            if !foreign {
                gaps.insert(format!("unattributed shared file left in place: {label}"));
            }
            continue;
        }
        if path.to_string_lossy().ends_with(".prompt.bak") {
            versions.push(PlanVersion {
                path: root.join(format!(".dev/plans/{scope}.prompt.md")),
                sha256: digest_bytes(&raw),
                recipe: Some(json!({"file":path})),
            });
            continue;
        }
        items.add_archive_item(None, &label, "run", json!({"file":path}))?;
        let parsed = if captured_process_output(&path) {
            None
        } else {
            serde_json::from_slice::<Value>(&raw).ok()
        };
        if let Some(mut value) = parsed {
            let mut named = BTreeSet::new();
            if let Some(run) = own_run {
                if let Some(cleaned) = cleaned_host_artifacts(&path, &raw, root, run, scope)? {
                    let state = std::mem::take(&mut value["state"]);
                    registered_archive_paths(
                        &state,
                        root,
                        &mut named,
                        &mut embedded,
                        &mut removed,
                        Some(&cleaned),
                    )?;
                    host_removed.extend([cleaned.snapshot, cleaned.spec]);
                }
            }
            registered_archive_paths(&value, root, &mut named, &mut embedded, &mut removed, None)?;
            registered.extend(named.iter().cloned());
            pending.extend(named);
        }
    }
    for (path, bytes, _) in gap_markers(root)? {
        gaps.insert(format!(
            "unowned usage-gap marker left in place: {} sha256 {}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            digest_bytes(&bytes)
        ));
    }

    // Code and plan versions: a reference when durable history keeps it, otherwise its bytes.
    let refs = durable_refs(root, scope)?;
    let code = if kind == "run" {
        let base = store
            .read(id, "run")
            .ok()
            .and_then(|record| record.content["git_base"].as_str().map(str::to_owned))
            .filter(|base| base != "unknown");
        let last = match terminal["handoff"]["head"].as_str() {
            Some(head) => head.to_owned(),
            None => run_archive_git_line(root, &["rev-parse", "HEAD"])?,
        };
        let kept = refs
            .iter()
            .find(|name| cleanup_git(root, &["merge-base", "--is-ancestor", &last, name]).is_some())
            .cloned();
        if kept.is_none() {
            let base = base.as_deref().ok_or_else(|| {
                archive_error("unreachable final commit has no recorded base commit")
            })?;
            items.add_archive_item(
                Some("git/changes.diff".into()),
                "git:diff",
                "run",
                json!({"diff":[base, last]}),
            )?;
        }
        json!({"base_commit":base,"final_commit":last,"final_reachable_from":kept})
    } else {
        json!({"not_applicable":"no run is bound to this entry"})
    };
    for suffix in [".md", ".prompt.md"] {
        let path = plans.join(format!("{scope}{suffix}"));
        if path.is_file() {
            versions.push(PlanVersion {
                sha256: digest_bytes(&fs::read(&path)?),
                recipe: Some(json!({"file":path})),
                path,
            });
        }
    }
    if kind == "entry" {
        for (record, _) in records.values() {
            let Some(sha256) = record.content["prompt_sha256"].as_str() else {
                continue;
            };
            if record.source_kind == "preflight-entry"
                && !versions.iter().any(|version| version.sha256 == sha256)
            {
                let path = plans.join(format!("{scope}.prompt.md"));
                let relative = format!(".dev/plans/{scope}.prompt.md");
                if durable_version(root, &refs, &relative, sha256)?.is_some() {
                    versions.push(PlanVersion {
                        path,
                        sha256: sha256.to_owned(),
                        recipe: None,
                    });
                } else {
                    gaps.insert(format!("prompt version not retained: sha256 {sha256}"));
                }
            }
        }
    }
    let mut grouped: BTreeMap<(String, PathBuf), Vec<Value>> = BTreeMap::new();
    for version in versions {
        grouped
            .entry((version.sha256, version.path))
            .or_default()
            .extend(version.recipe);
    }
    let mut referenced = Vec::new();
    for ((sha256, path), recipes) in grouped {
        let relative = path
            .strip_prefix(root)
            .map_err(|_| archive_error("recorded plan path is outside the worktree"))?
            .to_string_lossy()
            .replace('\\', "/");
        if let Some((commit, blob)) = durable_version(root, &refs, &relative, &sha256)? {
            referenced.push(json!({"path":relative,"sha256":sha256,"commit":commit,"blob":blob}));
            continue;
        }
        let matches = |recipe: &Value| {
            recipe_bytes(common, root, recipe).is_ok_and(|bytes| digest_bytes(&bytes) == sha256)
        };
        let recipe = recipes
            .into_iter()
            .chain([json!({"file":path})])
            .find(|recipe| matches(recipe))
            .or_else(|| {
                let commits = cleanup_git(root, &["log", "--format=%H", "HEAD", "--", &relative])?;
                String::from_utf8_lossy(&commits)
                    .lines()
                    .map(|commit| json!({"blob":format!("{commit}:{relative}")}))
                    .find(|recipe| matches(recipe))
            })
            .ok_or_else(|| {
                archive_error(format!(
                    "missing required source version: {relative} sha256 {sha256}"
                ))
            })?;
        let name = items.add_archive_item(
            Some(format!(
                "versions/{}-{}",
                &sha256[..16.min(sha256.len())],
                run_archive_name_part(relative.rsplit('/').next().unwrap_or(&relative))
            )),
            &relative,
            "run",
            recipe,
        )?;
        referenced.push(json!({"path":relative,"sha256":sha256,"stored":name}));
    }

    // Governance results are computed once. A retry reads these saved items.
    let metrics = match &frozen {
        Some(frozen) => {
            for (name, mut text) in run_archive_metrics(root, frozen)? {
                // A result can quote a record, and a record can embed a plan or prompt body.
                for record in &frozen.records {
                    let mut snapshots = Vec::new();
                    snapshot_texts(&record.content, &mut snapshots, "");
                    for (_, body) in snapshots {
                        let reference = format!("version_sha256 {}", digest_bytes(body.as_bytes()));
                        text = text.replace(&format!("{body:?}"), &format!("{reference:?}"));
                    }
                }
                items.add_archive_item(
                    Some(format!("metrics/{name}.txt")),
                    &format!("metric:{name}"),
                    "run",
                    json!({"inline":text}),
                )?;
            }
            for gap in &frozen.missing_references {
                gaps.insert(format!(
                    "missing reference: {} from {}/{}: {}",
                    gap.reference, gap.source_scope, gap.source_id, gap.reason
                ));
            }
            json!("metrics/")
        }
        None => json!({"not_applicable":"no run is bound to this entry"}),
    };

    let manifest = json!({"schema_version":RUN_ARCHIVE_SCHEMA,
        "identity":{"kind":kind,"id":id},"plan":scope,"source_worktree":root,
        "outcome":terminal["outcome"],"end_unix_ms":end,"cutoff_unix_ms":cutoff,
        "gal_version":env!("CARGO_PKG_VERSION"),
        "boundary_note":"Archive cost and results recorded after the cutoff are not included.",
        "code":code,"versions":referenced,"metrics":metrics,"gaps":gaps});
    let usage = frozen
        .as_ref()
        .map(|frozen| frozen.observations.as_slice())
        .unwrap_or_default();
    let summary = run_archive_summary(&manifest, &mut timeline, usage, &items.items);
    items.add_archive_item(
        Some(RUN_ARCHIVE_SUMMARY.into()),
        "summary",
        "run",
        json!({"inline":summary}),
    )?;
    let mut manifest = manifest;
    manifest["items"] =
        serde_json::to_value(&items.items).map_err(|error| archive_error(error.to_string()))?;
    Ok(manifest)
}

fn run_archive_metrics(
    root: &Path,
    frozen: &FrozenInputs,
) -> Result<Vec<(&'static str, String)>, CaptureError> {
    use pipeline::report::metrics;
    let input =
        MetricInput::from_frozen(frozen).map_err(|error| archive_error(error.to_string()))?;
    let roster =
        match fs::read_to_string(root.join("plugins/gal-core/conventions/governance-report.md")) {
            Ok(text) => text,
            Err(_) => pipeline::report::evidence::embedded_roster().to_owned(),
        };
    fn shown<T: std::fmt::Debug, E: std::fmt::Display>(result: Result<T, E>) -> String {
        match result {
            Ok(value) => format!("{value:#?}\n"),
            Err(error) => format!("error: {error}\n"),
        }
    }
    let population = "actual";
    Ok(vec![
        (
            "state-consistency",
            format!("{:#?}\n", metrics::state_consistency(&input, population)),
        ),
        (
            "receipt-rejection",
            format!("{:#?}\n", metrics::receipt_rejection(&input, population)),
        ),
        ("security", shown(metrics::security(&input, population))),
        (
            "correctness",
            shown(metrics::correctness(&input, population)),
        ),
        (
            "cost-efficiency",
            shown(metrics::cost_efficiency(&input, population)),
        ),
        (
            "failure-recovery",
            shown(metrics::failure_recovery(&input, population)),
        ),
        (
            "correction-effectiveness",
            shown(correction_effectiveness(
                &input,
                population,
                CorrectionScope::Run,
            )),
        ),
        (
            "design-effectiveness",
            shown(pipeline::report::design::design_effectiveness(
                &input, population, &roster,
            )),
        ),
    ])
}

fn run_archive_summary(
    manifest: &Value,
    timeline: &mut [(u64, String, &EvidenceRecord)],
    usage: &[pipeline::usage::reconcile::ObservationRecord],
    items: &BTreeMap<String, Value>,
) -> String {
    timeline.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let shown = |value: &Value| match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    let mut text = String::from("# Execution summary\n\n");
    for field in [
        "identity",
        "plan",
        "outcome",
        "end_unix_ms",
        "cutoff_unix_ms",
        "gal_version",
        "code",
        "boundary_note",
    ] {
        text.push_str(&format!("- {field}: {}\n", shown(&manifest[field])));
    }
    text.push_str("\n## Records in order\n\n");
    text.push_str("Records with the same time have no confirmed order.\n\n");
    text.push_str("| Time (ms) | Phase | Task | Attempt | Kind | Record |\n");
    text.push_str("| --- | --- | --- | --- | --- | --- |\n");
    let mut attempts: Vec<&str> = Vec::new();
    for (time, name, record) in timeline.iter() {
        let attempt = record.attempt_id.as_deref();
        if let Some(attempt) = attempt.filter(|attempt| !attempts.contains(attempt)) {
            attempts.push(attempt);
        }
        text.push_str(&format!(
            "| {time} | {} | {} | {} | {} | [{}]({name}) |\n",
            record.phase,
            record.task_id.as_deref().unwrap_or("-"),
            attempt.unwrap_or("-"),
            record.source_kind,
            record.event_id,
        ));
    }
    text.push_str("\n## Usage by attempt\n\n| Attempt | Usage |\n| --- | --- |\n");
    for attempt in attempts {
        let count = usage
            .iter()
            .filter(|record| record.observation.identity.attempt_id.as_deref() == Some(attempt))
            .count();
        let value = match count {
            0 => "not provided".to_owned(),
            count => format!("{count} observation(s)"),
        };
        text.push_str(&format!("| {attempt} | {value} |\n"));
    }
    text.push_str("\n## Plan and prompt versions\n\n");
    for version in manifest["versions"].as_array().into_iter().flatten() {
        match version["stored"].as_str() {
            Some(name) => text.push_str(&format!(
                "- {}: [{name}]({name})\n",
                shown(&version["path"])
            )),
            None => text.push_str(&format!(
                "- {}: commit {} blob {}\n",
                shown(&version["path"]),
                shown(&version["commit"]),
                shown(&version["blob"])
            )),
        }
    }
    text.push_str("\n## Evidence files\n\n");
    for name in items.keys().filter(|name| !name.starts_with("records/")) {
        text.push_str(&format!("- [{name}]({name})\n"));
    }
    text.push_str("\n## Known gaps\n\n");
    let gaps: Vec<_> = manifest["gaps"].as_array().into_iter().flatten().collect();
    if gaps.is_empty() {
        text.push_str("None recorded.\n");
    }
    for gap in gaps {
        text.push_str(&format!("- {}\n", shown(gap)));
    }
    text
}

/// The package bytes of each item of a saved selection. A changed or missing source refuses.
fn run_archive_bodies(
    common: &Path,
    root: &Path,
    manifest: &Value,
) -> Result<BTreeMap<String, Vec<u8>>, CaptureError> {
    let items = manifest["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let mut bodies = BTreeMap::new();
    for (name, item) in items {
        let origins = item["origins"]
            .as_array()
            .filter(|origins| !origins.is_empty())
            .ok_or_else(|| archive_error("archive item lacks an origin"))?;
        for origin in origins {
            let raw = recipe_bytes(common, root, &origin["recipe"])?;
            let label = origin["source"].as_str().unwrap_or(name);
            let sealed = archived_source(SourceClass::Live, Path::new(label), &raw)?;
            if sealed.original_sha256.as_deref() != origin["original_sha256"].as_str()
                || sealed.archived_sha256.as_deref() != item["sha256"].as_str()
            {
                return Err(archive_error(format!(
                    "archive source changed after selection: {label}"
                )));
            }
            bodies.insert(
                name.clone(),
                sealed.content.unwrap_or_default().into_bytes(),
            );
        }
    }
    Ok(bodies)
}

/// The manifest inside the ZIP. It keeps identities and digests and leaves out the local paths
/// and recipes that only a retry needs.
fn published_manifest(selection: &Value) -> Value {
    let mut manifest = selection.clone();
    if let Some(fields) = manifest.as_object_mut() {
        fields.remove("source_worktree");
    }
    for item in manifest["items"]
        .as_object_mut()
        .into_iter()
        .flat_map(|items| items.values_mut())
    {
        for origin in item["origins"].as_array_mut().into_iter().flatten() {
            if let Some(fields) = origin.as_object_mut() {
                fields.remove("recipe");
            }
        }
    }
    manifest
}

fn run_archive_zip(
    manifest: &Value,
    bodies: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<u8>, CaptureError> {
    use std::io::Write;
    let failed = |error: &dyn std::fmt::Display| archive_error(format!("ZIP write: {error}"));
    // Fixed order, time and method make a retry produce the same bytes.
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o644);
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let manifest = serde_json::to_vec_pretty(&published_manifest(manifest))
        .map_err(|error| archive_error(error.to_string()))?;
    for (name, body) in std::iter::once((RUN_ARCHIVE_MANIFEST, &manifest))
        .chain(bodies.iter().map(|(name, body)| (name.as_str(), body)))
    {
        writer
            .start_file(name, options)
            .map_err(|error| failed(&error))?;
        writer.write_all(body).map_err(|error| failed(&error))?;
    }
    Ok(writer
        .finish()
        .map_err(|error| failed(&error))?
        .into_inner())
}

/// Reads every entry of an archive back and compares it with the saved selection.
fn check_run_archive_bytes(bytes: &[u8], manifest: &Value) -> Result<(), CaptureError> {
    use std::io::Read;
    let failed = |error: &dyn std::fmt::Display| archive_error(format!("ZIP read: {error}"));
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| failed(&error))?;
    let items = manifest["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let mut contents = BTreeMap::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|error| failed(&error))?;
        let name = file.name().map_err(|error| failed(&error))?.into_owned();
        let mut body = Vec::new();
        file.read_to_end(&mut body)
            .map_err(|error| failed(&error))?;
        if contents.insert(name, body).is_some() {
            return Err(archive_error("archive holds a duplicate entry"));
        }
    }
    let stored: Value = contents
        .remove(RUN_ARCHIVE_MANIFEST)
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| archive_error("archive manifest is unreadable"))?;
    if stored != published_manifest(manifest) {
        return Err(archive_error(
            "archive manifest differs from the saved selection",
        ));
    }
    if !contents.keys().eq(items.keys()) {
        return Err(archive_error("archive entries differ from its manifest"));
    }
    for (name, body) in &contents {
        if items[name]["sha256"].as_str() != Some(digest_bytes(body).as_str()) {
            return Err(archive_error(format!("archive entry changed: {name}")));
        }
    }
    let summary = contents
        .get(RUN_ARCHIVE_SUMMARY)
        .map(|body| String::from_utf8_lossy(body))
        .ok_or_else(|| archive_error("archive lacks its summary"))?;
    for link in summary.split("](").skip(1) {
        let target = link.split(')').next().unwrap_or_default();
        if !contents.contains_key(target) {
            return Err(archive_error(format!(
                "summary reference is outside the archive: {target}"
            )));
        }
    }
    Ok(())
}

fn run_archive_file_name(manifest: &Value) -> Result<String, CaptureError> {
    let field = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.is_empty() && run_archive_name_part(text) == *text)
            .map(str::to_owned)
            .ok_or_else(|| archive_error("unsafe archive name field"))
    };
    let end = manifest["end_unix_ms"]
        .as_u64()
        .ok_or_else(|| archive_error("missing archive end time"))?;
    let time = super::test_engine::utc_rfc3339(UNIX_EPOCH + std::time::Duration::from_millis(end))
        .replace(['-', ':', '.'], "");
    Ok(format!(
        "{time}__{}__{}.zip",
        field(&manifest["plan"])?,
        field(&manifest["identity"]["id"])?
    ))
}

/// Writes a temporary file, reads it back and publishes it without replacing any file.
fn publish_run_archive(
    primary: &Path,
    manifest: &Value,
    bytes: &[u8],
) -> Result<PathBuf, CaptureError> {
    let directory = primary.join(".dev/reports/evidences");
    let target = directory.join(run_archive_file_name(manifest)?);
    check_archive_path(&target)?;
    let existing = |target: &Path| -> Result<(), CaptureError> {
        if fs::read(target)? != bytes {
            return Err(archive_error(format!(
                "a different archive already has the name {}",
                target.display()
            )));
        }
        check_run_archive_bytes(bytes, manifest)
    };
    if target.try_exists()? {
        existing(&target)?;
        return Ok(target);
    }
    let temporary = target.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let published = (|| -> Result<(), CaptureError> {
        archive_write(&temporary, bytes)?;
        #[cfg(test)]
        tests::run_archive_write_hook(&temporary);
        let written = fs::read(&temporary)?;
        if written != bytes {
            return Err(archive_error("archive read-back differs"));
        }
        check_run_archive_bytes(&written, manifest)?;
        match fs::hard_link(&temporary, &target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => existing(&target),
            Err(error) => Err(error.into()),
        }
    })();
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound && published.is_ok() => {
            return Err(error.into())
        }
        _ => {}
    }
    published.map(|()| target)
}

fn run_archive_context(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<(PathBuf, PathBuf, String, Value), CaptureError> {
    check_archive_path(worktree)?;
    let root = worktree.canonicalize()?;
    let common = super::usage::git_common_dir_in(&root)
        .map_err(CaptureError)?
        .canonicalize()?;
    let scope = identity.evidence_scope()?;
    let terminal = retired_record(&EvidenceStore::open(&common)?, &scope)?
        .ok_or_else(|| archive_error("this execution has no terminal record"))?
        .content;
    if terminal["source_worktree"] != json!(root) {
        return Err(archive_error("terminal record names another worktree"));
    }
    Ok((root, common, scope, terminal))
}

fn saved_selection(common: &Path, scope: &str) -> Result<Option<Value>, CaptureError> {
    match EvidenceStore::open(common)?.read(scope, SELECTION_EVENT) {
        Ok(record) => Ok(Some(record.content)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Builds the single ZIP of one ended execution in the primary checkout. The first successful
/// source selection is saved, so a retry reuses its name, end time, sources and results. It
/// removes no source.
pub(crate) fn assemble_run_archive(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<RunArchive, CaptureError> {
    let (root, common, scope, terminal) = run_archive_context(worktree, identity)?;
    let primary = primary_checkout_root(&root, &common)?;
    let _operation = lock(&common)?;
    let manifest = match saved_selection(&common, &scope)? {
        Some(manifest) => manifest,
        None => {
            let manifest = select_run_archive(&common, &root, identity, &terminal)?;
            let operation = format!("op-{}", &digest_bytes(scope.as_bytes())[..16]);
            let mut record = event(
                &scope,
                &operation,
                SELECTION_EVENT,
                "pipeline",
                SELECTION_EVENT,
                manifest.clone(),
            );
            record.recorded_at_unix_ms = record
                .recorded_at_unix_ms
                .max(manifest["cutoff_unix_ms"].as_u64().unwrap_or_default() + 1);
            EvidenceStore::open(&common)?.publish(&record)?;
            manifest
        }
    };
    let bodies = run_archive_bodies(&common, &root, &manifest)?;
    let bytes = run_archive_zip(&manifest, &bodies)?;
    let path = publish_run_archive(&primary, &manifest, &bytes)?;
    Ok(RunArchive {
        path,
        sha256: digest_bytes(&bytes),
    })
}

/// Verifies the published ZIP of exactly this execution against its saved selection. It writes
/// nothing.
pub(crate) fn verify_run_archive(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<RunArchive, CaptureError> {
    let (root, common, scope, _) = run_archive_context(worktree, identity)?;
    let primary = primary_checkout_root(&root, &common)?;
    let manifest = saved_selection(&common, &scope)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let (kind, id) = identity.kind_and_id();
    if manifest["identity"] != json!({"kind":kind,"id":id})
        || manifest["source_worktree"] != json!(root)
    {
        return Err(archive_error("archive identity mismatch"));
    }
    let path = primary
        .join(".dev/reports/evidences")
        .join(run_archive_file_name(&manifest)?);
    check_archive_path(&path)?;
    let bytes = fs::read(&path).map_err(|error| {
        archive_error(format!("archive unavailable: {}: {error}", path.display()))
    })?;
    check_run_archive_bytes(&bytes, &manifest)?;
    Ok(RunArchive {
        path,
        sha256: digest_bytes(&bytes),
    })
}

/// What one cleanup of an archived execution did.
#[derive(Debug, Default)]
pub(crate) struct ArchivedCleanup {
    pub removed: Vec<PathBuf>,
    /// Items that stay because they could not be proven to be this execution's unchanged records,
    /// or could not be removed. A later call tries them again.
    pub incomplete: Vec<String>,
}

/// A file is possibly a write of a newer run when it changed after that run was associated. File
/// times can lag the clock of the record by a few milliseconds, so the margin keeps such files.
const REUSE_MARGIN_MS: u128 = 100;

/// Removes the runtime files of one archived execution. Only members that the verified ZIP lists
/// below `.dev/pipeline/` and that still hold the archived bytes are removed. The ZIP, the plan,
/// the prompt, Context records, external outputs and live lock nodes are never touched. The
/// operation lock is held until the cleanup ends. A repeated call finishes what is left.
pub(crate) fn clean_archived_run(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<ArchivedCleanup, CaptureError> {
    let (root, common, scope, terminal) = run_archive_context(worktree, identity)?;
    let _operation = archive_operation_lock(&common)?;
    verify_run_archive(&root, identity)?;
    let selection = saved_selection(&common, &scope)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let plan = terminal["plan_scope"]
        .as_str()
        .ok_or_else(|| archive_error("terminal record lacks plan_scope"))?;
    correction_store_id(&json!(plan))?;
    let end = terminal["end_unix_ms"]
        .as_u64()
        .ok_or_else(|| archive_error("terminal record lacks end_unix_ms"))?;
    let store = EvidenceStore::open(&common)?;
    let pipeline_root = root.join(".dev").join("pipeline");
    let directory = pipeline_root.join(plan);
    let (kind, id) = identity.kind_and_id();

    let writers = if kind == "run" {
        archive_evidence_entries(&common, &root, id, plan)?
    } else {
        let mut writers = BTreeSet::from([scope.clone()]);
        writers.extend(chain_writer_entries(&store, &scope)?);
        writers
    };
    archive_writers_stopped(&common, &writers, &root, plan)?;

    let generations = run_generations(&store, &directory.join("preflight.receipt.md"))?;
    let newer = generations
        .iter()
        .filter(|record| {
            record.content["run_id"].as_str() != Some(id) && record.recorded_at_unix_ms >= end
        })
        .map(|record| u128::from(record.recorded_at_unix_ms))
        .min();
    // Link nodes are not ZIP members. Only a run that is the sole run of its scope owns them.
    // All of them are classified here, so an unsupported node refuses before any removal.
    let sole = kind == "run"
        && !generations.is_empty()
        && generations
            .iter()
            .all(|record| record.content["run_id"].as_str() == Some(id));
    check_archive_path(&directory)?;
    let mut links = if kind == "run" && directory.is_dir() {
        super::pipeline_clean::scope_link_nodes(&directory).map_err(archive_error)?
    } else {
        Vec::new()
    };
    links.retain(|(path, _)| !excluded_run_source(&root, path));

    let mut members: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    let items = selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    for origin in items
        .values()
        .flat_map(|item| item["origins"].as_array().into_iter().flatten())
        .filter(|origin| origin["membership"] == "run")
    {
        let (Some(path), Some(sha256)) = (
            origin["recipe"]["file"].as_str(),
            origin["original_sha256"].as_str(),
        ) else {
            continue;
        };
        let path = Path::new(path);
        let Ok(relative) = comparable_path(path)
            .strip_prefix(comparable_path(&pipeline_root))
            .map(Path::to_path_buf)
        else {
            continue;
        };
        let plain = relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        let path = pipeline_root.join(relative);
        if plain && !excluded_run_source(&root, &path) {
            members.entry(path).or_default().insert(sha256.to_owned());
        }
    }

    let unchanged_terminal = || -> Result<(), CaptureError> {
        if retired_record(&store, &scope)?.is_none_or(|record| record.content != terminal) {
            return Err(archive_error("the terminal record changed during cleanup"));
        }
        Ok(())
    };
    let mut cleanup = ArchivedCleanup::default();
    for (path, digests) in &members {
        unchanged_terminal()?;
        match remove_archived_member(path, digests, newer) {
            Ok(true) => cleanup.removed.push(path.clone()),
            Ok(false) => {}
            Err(reason) => cleanup
                .incomplete
                .push(format!("{}: {reason}", run_archive_label(&root, path))),
        }
    }
    // A link at a member path, or above one, replaced an archived record. Its member reports it.
    links.retain(|(path, _)| !members.keys().any(|member| member.starts_with(path)));
    for (path, node) in links {
        unchanged_terminal()?;
        let label = run_archive_label(&root, &path);
        if !sole {
            cleanup
                .incomplete
                .push(format!("{label}: link node of a shared scope"));
            continue;
        }
        match node.remove(&path) {
            Ok(()) => cleanup.removed.push(path),
            Err(error) => cleanup.incomplete.push(format!("{label}: {error}")),
        }
    }

    // Directories that this cleanup emptied. The scope directory and the lock nodes stay.
    if newer.is_none() {
        for path in members.keys().chain(&cleanup.removed) {
            for parent in path.ancestors().skip(1) {
                let below_scope = parent
                    .strip_prefix(&pipeline_root)
                    .is_ok_and(|relative| relative.components().count() > 1);
                // `remove_dir` fails on a directory that still holds anything.
                if !below_scope
                    || check_archive_path(parent).is_err()
                    || (parent.exists() && fs::remove_dir(parent).is_err())
                {
                    break;
                }
            }
        }
    }
    Ok(cleanup)
}

/// Removes one archived member. `false` means that it is already gone.
fn remove_archived_member(
    path: &Path,
    digests: &BTreeSet<String>,
    newer: Option<u128>,
) -> Result<bool, CaptureError> {
    check_archive_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(archive_error("the path no longer names a file"));
    }
    if let Some(newer) = newer {
        let modified = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(|error| archive_error(error.to_string()))?
            .as_millis();
        if modified + REUSE_MARGIN_MS >= newer {
            return Err(archive_error("a newer run may have reused the path"));
        }
    }
    if !digests.contains(&digest_bytes(&fs::read(path)?)) {
        return Err(archive_error("the content changed after the archive"));
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The evidence entries of every operation of one preflight refusal chain.
fn chain_writer_entries(
    store: &EvidenceStore,
    root_entry: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    Ok(entries(store, root_entry)?
        .iter()
        .filter_map(|record| entry_id(&record.operation_id).ok())
        .collect())
}

/// Publishes the ZIP of an execution that has a terminal record, then removes its runtime files.
/// A ZIP that already verifies is kept, so a retry finishes the cleanup from it.
pub(crate) fn archive_pipeline_terminal(
    worktree: &Path,
    identity: &ArchiveIdentity,
) -> Result<(RunArchive, ArchivedCleanup), CaptureError> {
    let archive = match verify_run_archive(worktree, identity) {
        Ok(archive) => archive,
        Err(_) => assemble_run_archive(worktree, identity)?,
    };
    let cleanup = clean_archived_run(worktree, identity)?;
    Ok((archive, cleanup))
}

/// Archives on request, for an interrupted closeout, an abandoned run or a refused preflight
/// chain. Only an abandonment and a refusal chain create the terminal record here.
pub(crate) fn request_terminal_archive(
    worktree: &Path,
    prompt: &Path,
    identity: &ArchiveIdentity,
    abandon: bool,
) -> Result<(RunArchive, ArchivedCleanup), CaptureError> {
    let root = worktree.canonicalize()?;
    let common = super::usage::git_common_dir_in(&root)
        .map_err(CaptureError)?
        .canonicalize()?;
    let scope = super::dispatch::resolve_scope(prompt).map_err(CaptureError)?;
    let evidence_scope = identity.evidence_scope()?;
    let store = EvidenceStore::open(&common)?;
    let recorded = retired_record(&store, &evidence_scope)?;
    if recorded
        .as_ref()
        .is_some_and(|record| record.content["plan_scope"] != json!(scope))
    {
        return Err(archive_error("the terminal record names another plan"));
    }
    match identity {
        ArchiveIdentity::Run(run) if abandon => {
            if recorded.is_none() {
                let writers = archive_evidence_entries(&common, &root, run, &scope)?;
                archive_writers_stopped(&common, &writers, &root, &scope)?;
            }
            record_pipeline_terminal(&root, prompt, run, "abandoned")?;
        }
        ArchiveIdentity::Run(_) if recorded.is_none() => {
            return Err(archive_error(
                "this run has no terminal record; only --abandon ends a resumable run",
            ));
        }
        ArchiveIdentity::Entry(operation) if recorded.is_none() => {
            let _operation = lock(&common)?;
            verify_entry_parent(&store, &root, &scope, operation)?;
            let writers = chain_writer_entries(&store, &evidence_scope)?;
            archive_writers_stopped(&common, &writers, &root, &scope)?;
            let ended = now();
            let mut record = event(
                &evidence_scope,
                operation,
                TERMINAL_EVENT,
                "pipeline",
                TERMINAL_EVENT,
                json!({"plan_scope":scope,"source_worktree":root,"outcome":"refused",
                    "end_unix_ms":ended,"cutoff_unix_ms":ended}),
            );
            record.recorded_at_unix_ms = ended;
            store.publish(&record)?;
        }
        _ => {}
    }
    archive_pipeline_terminal(&root, identity)
}

/// Prints the result of a terminal archive step. A failure keeps the identity and a retry
/// command in view. `true` means that the ZIP exists and nothing of this execution is left.
pub(crate) fn report_terminal_archive(
    prompt: &Path,
    identity: &ArchiveIdentity,
    result: Result<(RunArchive, ArchivedCleanup), CaptureError>,
) -> bool {
    let (kind, id) = identity.kind_and_id();
    let (field, option) = match kind {
        "run" => ("run_id", "--run"),
        _ => ("entry_operation_id", "--entry-operation"),
    };
    let retry = format!(
        "retry: gal finalize-check {} --archive --boundary pipeline-terminal {option} {id}",
        prompt.display()
    );
    match result {
        Ok((archive, cleanup)) => {
            println!("evidence_zip: {}", archive.path.display());
            for item in &cleanup.incomplete {
                eprintln!("cleanup_incomplete: {item}");
            }
            if !cleanup.incomplete.is_empty() {
                eprintln!("{retry}");
            }
            cleanup.incomplete.is_empty()
        }
        Err(error) => {
            eprintln!("pipeline archive failed: {error}");
            eprintln!("{field}: {id}");
            eprintln!("{retry}");
            false
        }
    }
}

/// The run of the latest generation at the receipt location of `scope`, retired or not. `None`
/// means that no run is associated with that location.
pub(crate) fn latest_scope_run(
    worktree: &Path,
    scope: &str,
) -> Result<Option<String>, CaptureError> {
    let root = worktree.canonicalize()?;
    let common = super::usage::git_common_dir_in(&root).map_err(CaptureError)?;
    let receipt = root
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");
    Ok(run_generations(&EvidenceStore::open(&common)?, &receipt)?
        .pop()
        .and_then(|record| record.content["run_id"].as_str().map(str::to_owned)))
}

/// Whether a handback check of `run` observed exactly this receipt text. A receipt that an
/// earlier run left at the same scope has no such observation.
pub(crate) fn handback_observed(
    worktree: &Path,
    run: &str,
    receipt: &str,
) -> Result<bool, CaptureError> {
    let common = super::usage::git_common_dir_in(worktree).map_err(CaptureError)?;
    Ok(entries(&EvidenceStore::open(&common)?, run)?
        .iter()
        .any(|record| {
            record.source_kind == "transition"
                && record.content["request"]["command"] == "pipeline-handback-check"
                && record.content["detail"]["receipt_text"] == receipt
        }))
}

/// The archived handback receipt of the latest run at `scope` when it ended with a design defect,
/// with the path of its verified ZIP. The receipt is for display only: it authorizes nothing.
pub(crate) fn read_archived_stop_receipt(
    worktree: &Path,
    scope: &str,
) -> Result<Option<(Vec<u8>, PathBuf)>, CaptureError> {
    let Ok(root) = worktree.canonicalize() else {
        return Ok(None);
    };
    let Ok(common) = super::usage::git_common_dir_in(&root) else {
        return Ok(None);
    };
    if !common.join("gal/evidence/v1").is_dir() {
        return Ok(None);
    }
    let common = common.canonicalize()?;
    let Some(run) = latest_scope_run(&root, scope)? else {
        return Ok(None);
    };
    let store = EvidenceStore::open(&common)?;
    if retired_record(&store, &run)?
        .is_none_or(|record| record.content["outcome"] != "design-defect")
    {
        return Ok(None);
    }
    let archive = verify_run_archive(&root, &ArchiveIdentity::Run(run.clone()))?;
    let selection = saved_selection(&common, &run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let items = selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let bytes = fs::read(&archive.path)?;
    if digest_bytes(&bytes) != archive.sha256 {
        return Err(archive_error("archive changed while it was read"));
    }
    let receipt = archived_scope_files(&root, scope, &bytes, items)?
        .remove("pipeline-handback-check.receipt.md")
        .ok_or_else(|| archive_error("the archive holds no handback receipt"))?;
    // Only a receipt of the design stop itself is replayed. Any other decision keeps the
    // success handoff rules, which refuse this run.
    let design = String::from_utf8_lossy(&receipt)
        .lines()
        .any(|line| line == "decision: design-defect");
    Ok(design.then_some((receipt, archive.path)))
}

/// The verified success handoff of the retired run at one scope, with the files that stay
/// readable after its live scope is gone.
pub(crate) struct ArchivedHandoff {
    pub run_id: String,
    /// Digest that later operations cite as their success handoff.
    pub sha256: String,
    pub coordinator_path: Option<String>,
    coordinator_revision: Option<u64>,
    coordinator_commit: Option<String>,
    head: String,
    /// Original and stored digests of the two pipeline receipts.
    receipts: Vec<(&'static str, [String; 2])>,
    /// Archived bytes by path below the scope directory.
    files: BTreeMap<String, Vec<u8>>,
}

impl ArchivedHandoff {
    pub(crate) fn archived_coordinator(
        &self,
    ) -> Result<pipeline::coordinator::CoordinatorState, CaptureError> {
        let bytes = self
            .files
            .get("coordinator.json")
            .ok_or_else(|| archive_error("the success handoff holds no coordinator"))?;
        serde_json::from_slice(bytes)
            .map_err(|error| archive_error(format!("coordinator malformed: {error}")))
    }

    pub(crate) fn handback_receipt(&self) -> Option<&[u8]> {
        self.files
            .get("pipeline-handback-check.receipt.md")
            .map(Vec::as_slice)
    }

    /// Refuses receipt text that disagrees with the success handoff. `name` is the file name of
    /// the receipt: a pipeline receipt must also be the exact archived receipt.
    pub(crate) fn check_receipt(&self, name: &str, text: &str) -> Result<(), CaptureError> {
        if let Some((_, digests)) = self.receipts.iter().find(|(known, _)| *known == name) {
            if !digests.contains(&digest_bytes(text.as_bytes())) {
                return Err(archive_error("receipt differs from the success handoff"));
            }
        }
        let field = |name: &str| receipt_field(text, name).map_err(CaptureError);
        let revision = self.coordinator_revision.map(|value| value.to_string());
        // Only the handback receipt carries a decision, and only its head is the verified one.
        let head = field("decision")?.map(|_| self.head.as_str());
        for (key, expected) in [
            ("run_id", Some(self.run_id.as_str())),
            ("coordinator_revision", revision.as_deref()),
            ("coordinator_commit", self.coordinator_commit.as_deref()),
            ("head", head),
        ] {
            if let (Some(actual), Some(expected)) = (field(key)?, expected) {
                if actual != expected {
                    return Err(archive_error(format!(
                        "receipt {key} differs from the success handoff"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Returns the success handoff of the retired run at `scope` after both its ZIP and the handoff
/// verify. `None` means that no run at this scope was retired, so live-file rules apply. A
/// retired run that fails any check is an error and never falls back to another binding.
pub(crate) fn read_archived_handoff(
    worktree: &Path,
    scope: &str,
) -> Result<Option<ArchivedHandoff>, CaptureError> {
    let Ok(root) = worktree.canonicalize() else {
        return Ok(None);
    };
    let Ok(common) = super::usage::git_common_dir_in(&root) else {
        return Ok(None);
    };
    if !common.join("gal/evidence/v1").is_dir() {
        return Ok(None);
    }
    let common = common.canonicalize()?;
    let directory = root.join(".dev").join("pipeline").join(scope);
    let store = EvidenceStore::open(&common)?;
    let generations = run_generations(&store, &directory.join("preflight.receipt.md"))?;
    let mut retired = None;
    for (index, generation) in generations.iter().enumerate() {
        let Some(run) = generation.content["run_id"].as_str() else {
            continue;
        };
        if let Some(record) = retired_record(&store, run)? {
            retired = Some((index, run.to_owned(), record.content));
        } else if saved_selection(&common, run)?.is_some() {
            // Only an ended run has a selection, so its terminal record was removed.
            return Err(archive_error("the success handoff is missing"));
        }
    }
    let Some((index, run, terminal)) = retired else {
        return Ok(None);
    };
    if index + 1 != generations.len() {
        return Err(archive_error("a newer run generation exists at this scope"));
    }
    let handoff = &terminal["handoff"];
    if terminal["outcome"] != "goal-verified" || !handoff.is_object() {
        return Err(archive_error("the retired run has no success handoff"));
    }
    if [&terminal, handoff].iter().any(|content| {
        content["run_id"] != json!(run)
            || content["plan_scope"] != json!(scope)
            || content["source_worktree"] != json!(root)
    }) {
        return Err(archive_error(
            "success handoff scope, run or worktree mismatch",
        ));
    }
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| archive_error("malformed success handoff"))
    };

    let executable = std::env::current_exe()?.canonicalize()?;
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: text(&handoff["binding_scope"])?,
        worktree_root: super::pipeline_execution::binding_path_text(&root),
        executable_path: super::pipeline_execution::binding_path_text(&executable),
        executable_sha256: digest_bytes(&fs::read(&executable)?),
    };
    if handoff["executable_path"] != json!(binding.executable_path)
        || handoff["executable_sha256"] != json!(binding.executable_sha256)
        || handoff["execution_binding_sha256"]
            != json!(binding
                .digest()
                .map_err(|error| archive_error(error.to_string()))?)
    {
        return Err(archive_error("success handoff executable binding mismatch"));
    }
    // Finalize commits on top of the verified head, so the head only has to stay in history.
    let head = text(&handoff["head"])?;
    if cleanup_git(&root, &["merge-base", "--is-ancestor", &head, "HEAD"]).is_none() {
        return Err(archive_error("success handoff commit mismatch"));
    }

    let identity = ArchiveIdentity::Run(run.clone());
    let archive = verify_run_archive(&root, &identity)?;
    let bytes = fs::read(&archive.path)?;
    if digest_bytes(&bytes) != archive.sha256 {
        return Err(archive_error("archive changed while it was read"));
    }
    let selection = saved_selection(&common, &run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let items = selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?;
    let mut files = archived_scope_files(&root, scope, &bytes, items)?;

    let mut receipts = Vec::new();
    for (key, name) in [
        ("coordinator", "coordinator.json"),
        ("preflight", "preflight.receipt.md"),
        ("handback", "pipeline-handback-check.receipt.md"),
    ] {
        let sealed = &handoff[key];
        if key == "coordinator" && sealed.is_null() {
            files.remove(name);
            continue;
        }
        let body = text(&sealed["redacted"])?.into_bytes();
        if sealed["redacted_sha256"] != json!(digest_bytes(&body)) {
            return Err(archive_error(format!("success handoff {key} changed")));
        }
        if key != "coordinator" {
            receipts.push((
                name,
                [
                    text(&sealed["original_sha256"])?,
                    text(&sealed["redacted_sha256"])?,
                ],
            ));
        }
        files.insert(name.to_owned(), body);
    }
    let receipt = |name: &str, key: &str| -> Result<Option<String>, CaptureError> {
        let body = files
            .get(name)
            .map(|body| String::from_utf8_lossy(body))
            .unwrap_or_default();
        receipt_field(&body, key)
            .map(|value| value.map(str::to_owned))
            .map_err(CaptureError)
    };
    let preflight = files
        .get("preflight.receipt.md")
        .map(|body| String::from_utf8_lossy(body))
        .unwrap_or_default();
    let envelope =
        super::finalize_check::parse_receipt_envelope(&preflight).map_err(CaptureError)?;
    let handback = "pipeline-handback-check.receipt.md";
    if envelope.binding_scope != binding.binding_scope
        || receipt("preflight.receipt.md", "run_id")?.as_deref() != Some(run.as_str())
        || receipt(handback, "decision")?.as_deref() != Some("goal-verified")
        || receipt(handback, "head")?.as_deref() != Some(head.as_str())
    {
        return Err(archive_error("success handoff receipt mismatch"));
    }
    let coordinator_revision = handoff["coordinator_revision"].as_u64();
    let coordinator_commit = receipt(handback, "coordinator_commit")?;
    let found = ArchivedHandoff {
        sha256: digest_bytes(&archive_json(handoff)?),
        coordinator_path: envelope.coordinator_path,
        run_id: run,
        coordinator_revision,
        coordinator_commit,
        head,
        receipts,
        files,
    };
    if !handoff["coordinator"].is_null() {
        let stored = found.archived_coordinator()?;
        if stored.plan_scope != scope || Some(stored.revision) != coordinator_revision {
            return Err(archive_error(
                "success handoff coordinator revision mismatch",
            ));
        }
    }
    // A coordinator that is still live must be the one that the handoff verified.
    match fs::read(directory.join("coordinator.json")) {
        Ok(live) => {
            let live: pipeline::coordinator::CoordinatorState = serde_json::from_slice(&live)
                .map_err(|error| archive_error(format!("coordinator malformed: {error}")))?;
            if Some(live.revision) != coordinator_revision
                || live
                    .accounting_run
                    .is_some_and(|accounting| accounting.run_id != found.run_id)
            {
                return Err(archive_error(
                    "the coordinator advanced past the success handoff",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(found))
}

/// The entries of a verified ZIP that were selected from files below the run scope.
fn archived_scope_files(
    root: &Path,
    scope: &str,
    bytes: &[u8],
    items: &serde_json::Map<String, Value>,
) -> Result<BTreeMap<String, Vec<u8>>, CaptureError> {
    use std::io::Read;
    let failed = |error: &dyn std::fmt::Display| archive_error(format!("ZIP read: {error}"));
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| failed(&error))?;
    let prefix = format!(".dev/pipeline/{scope}/");
    let directory = root.join(".dev").join("pipeline").join(scope);
    let mut files = BTreeMap::new();
    for (name, item) in items {
        let selected = item["origins"].as_array().into_iter().flatten();
        for origin in selected.filter(|origin| origin["recipe"]["file"].is_string()) {
            let Some(relative) = origin["source"]
                .as_str()
                .and_then(|source| source.strip_prefix(&prefix))
            else {
                continue;
            };
            let mut body = Vec::new();
            archive
                .by_name(name)
                .map_err(|error| failed(&error))?
                .read_to_end(&mut body)
                .map_err(|error| failed(&error))?;
            if files
                .insert(relative.to_owned(), body.clone())
                .is_some_and(|other| other != body)
            {
                return Err(archive_error(format!(
                    "two archived versions of {}",
                    directory.join(relative).display()
                )));
            }
        }
    }
    Ok(files)
}

/// Splits a path below `.dev/pipeline/<scope>/` of a Git worktree into the worktree, the scope
/// and the path below the scope.
fn split_scope_path(path: &Path) -> Option<(PathBuf, String, String)> {
    let absolute = std::path::absolute(path).ok()?;
    let text = absolute.to_string_lossy().replace('\\', "/");
    let (root, below) = text.rsplit_once("/.dev/pipeline/")?;
    let (scope, name) = below.split_once('/')?;
    let root = PathBuf::from(root.strip_prefix("//?/").unwrap_or(root));
    root.join(".git")
        .exists()
        .then(|| (root, scope.to_owned(), name.to_owned()))
}

/// The success handoff that can stand in for the missing file at `path`.
pub(crate) fn archived_handoff_for(path: &Path) -> Result<Option<ArchivedHandoff>, String> {
    let Some((root, scope, _)) = split_scope_path(path) else {
        return Ok(None);
    };
    read_archived_handoff(&root, &scope).map_err(|error| error.to_string())
}

/// Reads a file of a run scope. A live file always wins. A missing file is answered only by a
/// verified success handoff and its ZIP; `None` means that neither holds it.
pub(crate) fn read_scope_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => return Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let Some((_, _, name)) = split_scope_path(path) else {
        return Ok(None);
    };
    Ok(archived_handoff_for(path)?.and_then(|mut handoff| handoff.files.remove(&name)))
}

fn lock(common_dir: &Path) -> Result<fs::File, CaptureError> {
    fs::create_dir_all(common_dir.join("gal/evidence/v1"))?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(common_dir.join("gal/evidence/v1/.operation-lock"))?;
    file.lock_exclusive()?;
    Ok(file)
}
fn ownership(record: &EvidenceRecord) -> AttemptOwnership {
    let Some(pid) = record.content["owner_pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
    else {
        return AttemptOwnership::Unknown;
    };
    let observed = dispatch::dispatch::process_birth_identity(pid);
    if observed.as_deref().is_some()
        && observed.as_deref() == record.content["owner_birth"].as_str()
    {
        return AttemptOwnership::Live;
    }
    if observed.is_some() {
        return AttemptOwnership::Unknown;
    }
    #[cfg(target_os = "linux")]
    if Path::new("/proc").join(pid.to_string()).exists() {
        return AttemptOwnership::Unknown;
    }
    #[cfg(target_os = "windows")]
    {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output();
        return match output {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                if text.lines().any(|line| {
                    line.split(',')
                        .nth(1)
                        .is_some_and(|v| v.trim_matches('"') == pid.to_string())
                }) {
                    AttemptOwnership::Unknown
                } else {
                    AttemptOwnership::Dead
                }
            }
            _ => AttemptOwnership::Unknown,
        };
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    return AttemptOwnership::Unknown;
    #[cfg(target_os = "linux")]
    AttemptOwnership::Dead
}
fn inspect_unfinished(store: &EvidenceStore, common_dir: &Path) -> Result<u64, CaptureError> {
    let mut sequence = 0;
    for entry in fs::read_dir(common_dir.join("gal/evidence/v1"))? {
        let entry = entry?;
        let run = entry.file_name().to_string_lossy().into_owned();
        if !run.starts_with("entry-") || !entry.file_type()?.is_dir() {
            continue;
        }
        let records = entries(store, &run)?;
        for begin in records
            .iter()
            .filter(|r| r.source_kind == "operation-begin")
        {
            sequence = sequence.max(begin.content["sequence"].as_u64().unwrap_or(0));
            let end = format!("{}-end", begin.operation_id);
            let interrupted = format!("{}-interrupted", begin.operation_id);
            if records
                .iter()
                .any(|r| r.event_id == end || r.event_id == interrupted)
            {
                continue;
            }
            if ownership(begin) == AttemptOwnership::Dead {
                let content = json!({"status":"interrupted","ownership":"dead"});
                store.publish(&event(
                    &run,
                    &begin.operation_id,
                    &interrupted,
                    &begin.phase,
                    "operation-interrupted",
                    content,
                ))?;
            }
        }
    }
    Ok(sequence)
}
fn entry_id(op: &str) -> Result<String, CaptureError> {
    let hex = op
        .strip_prefix("op-")
        .filter(|x| {
            x.len() == 16
                && x.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| CaptureError("invalid operation id".into()))?;
    Ok(format!("entry-{hex}"))
}
fn binding(input: &BeginInput) -> Value {
    let reason = if input.host_session.is_none() {
        Some("session-absent")
    } else if !["codex", "claude"].contains(&input.host.as_str()) {
        Some("host-unsupported")
    } else {
        match bind_orchestrator(
            Some(&input.host),
            input.host_session.as_deref(),
            &input.worktree,
            "",
            0,
        ) {
            OrchestratorRecord::Bound(_) => None,
            _ => Some("session-mismatch"),
        }
    };
    match reason {
        Some(reason) => json!({"status":"unavailable", "reason":reason}),
        None => json!({"status":"verified", "reason":null}),
    }
}
fn marker(input: &BeginInput, message: &str) {
    let dir = input.worktree.join(".dev/pipeline/usage-gap");
    if fs::create_dir_all(&dir).is_ok() {
        let key = digest_bytes(input.invocation_id.as_bytes());
        let _ = fs::write(
            dir.join(format!("{}.json", &key[..16])),
            json!({"phase":input.phase,"invocation_id":input.invocation_id,"reason":message})
                .to_string(),
        );
    }
}
fn import_markers(
    store: &EvidenceStore,
    run: &str,
    op: &str,
    input: &BeginInput,
    operation_begin: &Value,
) -> Result<Vec<PathBuf>, CaptureError> {
    // Only markers written by an invocation of this operation are imported and removed: the
    // current one, or the one in `operation_begin`. Other markers stay and are returned as gaps.
    let mut gaps = Vec::new();
    for (path, bytes, content) in gap_markers(&input.worktree)? {
        let owned = content["invocation_id"].as_str().is_some_and(|id| {
            id == input.invocation_id || operation_begin["invocation_id"].as_str() == Some(id)
        });
        if !owned {
            gaps.push(path);
            continue;
        }
        let id = format!("gap-{}", &digest_bytes(&bytes)[..16]);
        let record = event(run, op, &id, &input.phase, "capture-gap", content);
        match store.read(run, &id) {
            Ok(_) => {}
            Err(StoreError::NotFound(_)) => {
                store.publish(&record)?;
            }
            Err(e) => return Err(e.into()),
        };
        fs::remove_file(path)?;
    }
    Ok(gaps)
}

/// The usage-gap markers of one worktree in path order, each with its original bytes and parsed
/// content. A body that is not JSON parses as null, so no invocation can claim it.
fn gap_markers(worktree: &Path) -> Result<Vec<(PathBuf, Vec<u8>, Value)>, CaptureError> {
    let files = match fs::read_dir(worktree.join(".dev/pipeline/usage-gap")) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut markers = Vec::new();
    for file in files {
        let path = file?.path();
        if !path.is_file() {
            continue;
        }
        let bytes = fs::read(&path)?;
        let content = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        markers.push((path, bytes, content));
    }
    markers.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(markers)
}

pub(crate) fn begin(common_dir: &Path, input: BeginInput) -> Result<BeginOutcome, CaptureError> {
    let result = begin_inner(common_dir, &input);
    if let Err(e) = &result {
        if !e.0.starts_with("Closed:") {
            marker(&input, &e.0);
        }
    }
    result
}
fn begin_inner(common_dir: &Path, input: &BeginInput) -> Result<BeginOutcome, CaptureError> {
    let store = EvidenceStore::open(common_dir)?;
    let _lock = lock(common_dir)?;
    let mut closure_run = input.run_id.as_deref();
    if let Some(run) = closure_run.filter(|_| input.phase == "finalize") {
        if retired_record(&store, run)?.is_some() {
            admit_retired_finalize(common_dir, input, run).map_err(|error| {
                archive_error(format!("Closed: pipeline run is retired: {error}"))
            })?;
            // The run's own terminal closure does not cover its admitted finalize accounting.
            closure_run = None;
        }
    }
    refuse_closed_worktree(
        common_dir,
        &input.worktree,
        input.plan_scope.as_deref(),
        closure_run,
    )?;
    let sequence = inspect_unfinished(&store, common_dir)?
        .checked_add(1)
        .ok_or_else(|| CaptureError("operation sequence exhausted".into()))?;
    if let Some(run) = input
        .run_id
        .as_ref()
        .filter(|_| matches!(input.phase.as_str(), "pipeline" | "finalize"))
    {
        for directory in fs::read_dir(common_dir.join("gal/evidence/v1"))? {
            let directory = directory?;
            let entry = directory.file_name().to_string_lossy().into_owned();
            if !entry.starts_with("entry-") || !directory.file_type()?.is_dir() {
                continue;
            }
            for record in entries(&store, &entry)? {
                if record.source_kind != "operation-begin"
                    || record.phase != input.phase
                    || record.content["run_id"].as_str() != Some(run)
                {
                    continue;
                }
                match store.read(&entry, &format!("{}-end", record.operation_id)) {
                    Ok(_) => continue,
                    Err(StoreError::NotFound(_)) => {}
                    Err(e) => return Err(e.into()),
                }
                let mut linked = record.clone();
                linked.run_id = run.clone();
                linked.event_id = format!("{}-{}", input.phase, record.operation_id);
                store.publish(&linked)?;
                import_markers(&store, &entry, &record.operation_id, input, &record.content)?;
                return Ok(BeginOutcome {
                    operation_id: record.operation_id,
                    binding: record.content["binding"].clone(),
                });
            }
        }
        for record in entries(&store, run)? {
            if record.source_kind == "operation-begin" && record.phase == input.phase {
                let entry = entry_id(&record.operation_id)?;
                match store.read(&entry, &format!("{}-end", record.operation_id)) {
                    Ok(_) => {}
                    Err(StoreError::NotFound(_)) => {
                        import_markers(
                            &store,
                            &entry,
                            &record.operation_id,
                            input,
                            &record.content,
                        )?;
                        return Ok(BeginOutcome {
                            operation_id: record.operation_id,
                            binding: record.content["binding"].clone(),
                        });
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
    let tuple = json!([
        1,
        input.phase,
        input.worktree.to_string_lossy(),
        input.host,
        input.host_session,
        input.invocation_id
    ]);
    let digest =
        digest_bytes(&serde_json::to_vec(&tuple).map_err(|e| CaptureError(e.to_string()))?);
    let op = format!("op-{}", &digest[..16]);
    let entry = entry_id(&op)?;
    match store.read(&entry, &op) {
        Ok(record) => {
            if let Some(run) = &input.run_id {
                let mut linked = record.clone();
                linked.run_id = run.clone();
                linked.event_id = format!("{}-{op}", input.phase);
                store.publish(&linked)?;
            }
            import_markers(&store, &entry, &op, input, &record.content)?;
            return Ok(BeginOutcome {
                operation_id: op,
                binding: record.content["binding"].clone(),
            });
        }
        Err(StoreError::NotFound(_)) => {}
        Err(e) => return Err(e.into()),
    }
    let binding = binding(input);
    let roster = read_design_roster_version(&input.worktree)?;
    let content = json!({"phase":input.phase,"invocation_id":input.invocation_id,"worktree":input.worktree,"host":input.host,"host_session":input.host_session,"binding":binding,"run_id":input.run_id,"owner_pid":input.owner_pid,"owner_birth":input.owner_pid.and_then(dispatch::dispatch::process_birth_identity),"sequence":sequence,"design_roster_version":roster.design_roster_version,"design_roster_reason":roster.reason});
    let record = event(&entry, &op, &op, &input.phase, "operation-begin", content);
    store.publish(&record)?;
    if let Some(run) = &input.run_id {
        let mut linked = record.clone();
        linked.run_id = run.clone();
        linked.event_id = format!("{}-{op}", input.phase);
        store.publish(&linked)?;
    }
    import_markers(&store, &entry, &op, input, &record.content)?;
    Ok(BeginOutcome {
        operation_id: op,
        binding,
    })
}

pub(crate) struct ArchiveRequest {
    pub target: Option<PathBuf>,
    pub run: String,
    pub worktree: PathBuf,
    pub boundary: String,
    pub proof: Option<String>,
    pub source_set: Option<String>,
    pub prior_proof: Option<String>,
}

/// Proof schema written by this binary. Schema 1 proofs stay readable with their original digest.
const ARCHIVE_SCHEMA: u32 = 2;
/// Schema of a boundary proof of a retired run. It reuses the terminal ZIP, so its items carry
/// digests only and later bodies stay in `EvidenceStore`.
const BOUNDARY_SCHEMA: u32 = 3;
/// Event identity of the reused ZIP in the evidence entry of a boundary.
const BOUNDARY_ARCHIVE_EVENT: &str = "boundary-archive";

/// Whether an archived item holds the current file, one earlier recorded version of it, or the
/// description of an auxiliary link node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceClass {
    Live,
    Historical,
    Link,
}

impl SourceClass {
    fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Historical => "historical",
            Self::Link => "link",
        }
    }
}

/// Recorded earlier versions, identified by path and original SHA-256.
type HistoricalSources = BTreeMap<(PathBuf, String), Vec<u8>>;

#[derive(Clone, PartialEq, Eq)]
struct ArchivedSource {
    class: SourceClass,
    path: PathBuf,
    original_sha256: Option<String>,
    original_length: usize,
    content: Option<String>,
    archived_sha256: Option<String>,
}

struct ArchiveProof {
    schema_version: u32,
    run_id: String,
    source_worktree: PathBuf,
    boundary: String,
    plan: PathBuf,
    scope: String,
    source_set_id: String,
    terminal_operation_id: String,
    prior_proof: Option<String>,
    redaction_rule_version: String,
    redaction_scope: String,
    closure_markers: BTreeMap<PathBuf, String>,
    archive_set: Vec<ArchivedSource>,
    to_delete_set: BTreeSet<PathBuf>,
    collector_versions: Value,
}

impl ArchiveProof {
    fn to_value(&self) -> Value {
        let sources: Vec<_> = self
            .archive_set
            .iter()
            .map(|source| {
                let mut item = json!({
                    "path":source.path,"original_sha256":source.original_sha256,
                    "original_length":source.original_length,"content":source.content,
                    "archived_sha256":source.archived_sha256
                });
                if self.schema_version >= ARCHIVE_SCHEMA {
                    item["class"] = json!(source.class.label());
                }
                item
            })
            .collect();
        json!({"schema_version":self.schema_version,"run_id":self.run_id,
            "source_worktree":self.source_worktree,"boundary":self.boundary,"plan":self.plan,
            "scope":self.scope,"source_set_id":self.source_set_id,"terminal_operation_id":self.terminal_operation_id,
            "prior_proof":self.prior_proof,"redaction_rule_version":self.redaction_rule_version,
            "redaction_scope":self.redaction_scope,"closure_markers":self.closure_markers,
            "archive_set":sources,"to_delete_set":self.to_delete_set,"collector_versions":self.collector_versions})
    }

    fn from_value(value: Value) -> Result<Self, CaptureError> {
        let string = |key| {
            value[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| archive_error(format!("missing proof field {key}")))
        };
        let paths = |key| {
            serde_json::from_value::<PathBuf>(value[key].clone())
                .map_err(|error| archive_error(error.to_string()))
        };
        let sources = value["archive_set"]
            .as_array()
            .ok_or_else(|| archive_error("missing archive set"))?;
        let schema_version = value["schema_version"]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|version| (1..=BOUNDARY_SCHEMA).contains(version))
            .ok_or_else(|| archive_error("invalid archive schema"))?;
        let mut archive_set = Vec::new();
        for source in sources {
            let class = match (schema_version, source.get("class")) {
                (1, None) => SourceClass::Live,
                (ARCHIVE_SCHEMA | BOUNDARY_SCHEMA, Some(Value::String(label)))
                    if label == "live" =>
                {
                    SourceClass::Live
                }
                (ARCHIVE_SCHEMA | BOUNDARY_SCHEMA, Some(Value::String(label)))
                    if label == "historical" =>
                {
                    SourceClass::Historical
                }
                (ARCHIVE_SCHEMA | BOUNDARY_SCHEMA, Some(Value::String(label)))
                    if label == "link" =>
                {
                    SourceClass::Link
                }
                _ => return Err(archive_error("unknown archive source class")),
            };
            let optional = |key| match &source[key] {
                Value::Null => Ok(None),
                Value::String(value) => Ok(Some(value.clone())),
                _ => Err(archive_error("malformed archive source")),
            };
            archive_set.push(ArchivedSource {
                class,
                path: serde_json::from_value(source["path"].clone())
                    .map_err(|error| archive_error(error.to_string()))?,
                original_sha256: optional("original_sha256")?,
                original_length: source["original_length"]
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or_else(|| archive_error("invalid archive length"))?,
                content: optional("content")?,
                archived_sha256: optional("archived_sha256")?,
            });
        }
        if schema_version >= ARCHIVE_SCHEMA {
            for (source, item) in sources.iter().zip(&archive_set) {
                check_archive_item(source, item, schema_version == BOUNDARY_SCHEMA)?;
            }
        }
        Ok(Self {
            schema_version,
            run_id: string("run_id")?,
            source_worktree: paths("source_worktree")?,
            boundary: string("boundary")?,
            plan: paths("plan")?,
            scope: string("scope")?,
            source_set_id: string("source_set_id")?,
            terminal_operation_id: string("terminal_operation_id")?,
            prior_proof: value["prior_proof"].as_str().map(str::to_owned),
            redaction_rule_version: string("redaction_rule_version")?,
            redaction_scope: string("redaction_scope")?,
            closure_markers: serde_json::from_value(value["closure_markers"].clone())
                .map_err(|error| archive_error(error.to_string()))?,
            archive_set,
            to_delete_set: serde_json::from_value(value["to_delete_set"].clone())
                .map_err(|error| archive_error(error.to_string()))?,
            collector_versions: value["collector_versions"].clone(),
        })
    }
}

/// Refuses a schema 2 item with unknown fields or fields that contradict its class.
fn check_archive_item(
    value: &Value,
    item: &ArchivedSource,
    stripped: bool,
) -> Result<(), CaptureError> {
    const FIELDS: [&str; 6] = [
        "class",
        "path",
        "original_sha256",
        "original_length",
        "content",
        "archived_sha256",
    ];
    if value
        .as_object()
        .is_none_or(|fields| fields.keys().any(|key| !FIELDS.contains(&key.as_str())))
    {
        return Err(archive_error("unknown archive source field"));
    }
    // A boundary proof keeps the content of link descriptors only.
    let body = stripped && item.class != SourceClass::Link;
    if body && item.content.is_some() {
        return Err(archive_error("contradictory archive source"));
    }
    let present = [
        item.original_sha256.is_some(),
        if body {
            item.original_sha256.is_some()
        } else {
            item.content.is_some()
        },
        item.archived_sha256.is_some(),
    ];
    let complete = present.iter().all(|present| *present);
    // Only a live item may record that its file is absent.
    let absent = item.class == SourceClass::Live
        && present.iter().all(|present| !present)
        && item.original_length == 0;
    if !complete && !absent {
        return Err(archive_error("contradictory archive source"));
    }
    if item.class == SourceClass::Link {
        let descriptor: Value = serde_json::from_str(item.content.as_deref().unwrap_or_default())
            .map_err(|_| archive_error("unknown link descriptor"))?;
        if descriptor.as_object().is_none_or(|fields| {
            fields.len() != 3
                || !descriptor["target"].is_string()
                || !descriptor["lossy"].is_boolean()
                || !descriptor["link_kind"]
                    .as_str()
                    .is_some_and(|kind| LINK_KINDS.contains(&kind))
        }) {
            return Err(archive_error("unknown link descriptor"));
        }
    }
    Ok(())
}

const LINK_KINDS: [&str; 4] = [
    "unix-symlink",
    "windows-file-symlink",
    "windows-dir-symlink",
    "windows-junction",
];

/// One link node as read from the file system without following it.
pub(crate) struct LinkNode {
    kind: &'static str,
    target: PathBuf,
}

impl LinkNode {
    fn target_bytes(&self) -> Vec<u8> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            self.target
                .as_os_str()
                .encode_wide()
                .flat_map(u16::to_le_bytes)
                .collect()
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::ffi::OsStrExt;
            self.target.as_os_str().as_bytes().to_vec()
        }
    }

    fn original_digest(&self) -> String {
        let mut bytes = self.kind.as_bytes().to_vec();
        bytes.push(0);
        bytes.extend(self.target_bytes());
        digest_bytes(&bytes)
    }

    fn archived(&self, path: &Path) -> Result<ArchivedSource, CaptureError> {
        let mut descriptor = json!({"link_kind":self.kind,"target":self.target.to_string_lossy(),
            "lossy":self.target.to_str().is_none()});
        redact_archive_value(&mut descriptor);
        let content = String::from_utf8(archive_json(&descriptor)?)
            .map_err(|error| archive_error(error.to_string()))?;
        Ok(ArchivedSource {
            class: SourceClass::Link,
            path: path.to_path_buf(),
            original_sha256: Some(self.original_digest()),
            original_length: self.target_bytes().len(),
            archived_sha256: Some(digest_bytes(content.as_bytes())),
            content: Some(content),
        })
    }

    /// Removes the node itself. The target is never opened.
    pub(crate) fn remove(&self, path: &Path) -> std::io::Result<()> {
        // `std` removes a directory link without a shell, so a link name cannot add commands.
        if matches!(self.kind, "windows-dir-symlink" | "windows-junction") {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    }
}

pub(crate) fn linked_metadata(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn link_kind(path: &Path) -> Result<&'static str, CaptureError> {
    #[cfg(windows)]
    {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES,
        };
        const SYMLINK_TAG: u32 = 0xA000_000C;
        const JUNCTION_TAG: u32 = 0xA000_0003;
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let mut info = FILE_ATTRIBUTE_TAG_INFO {
            FileAttributes: 0,
            ReparseTag: 0,
        };
        // SAFETY: the handle is open and `info` is a writable buffer of the stated size.
        let read = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let directory = file.metadata()?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        match info.ReparseTag {
            SYMLINK_TAG if directory => Ok("windows-dir-symlink"),
            SYMLINK_TAG => Ok("windows-file-symlink"),
            JUNCTION_TAG => Ok("windows-junction"),
            tag => Err(archive_error(format!(
                "unsupported reparse point {tag:#010x}: {}",
                path.display()
            ))),
        }
    }
    #[cfg(not(windows))]
    {
        if fs::symlink_metadata(path)?.file_type().is_symlink() {
            Ok("unix-symlink")
        } else {
            Err(archive_error(format!("not a link: {}", path.display())))
        }
    }
}

/// Reads a Unix symlink, Windows symlink, or junction. Any other node is refused.
pub(crate) fn read_link_node(path: &Path) -> Result<LinkNode, CaptureError> {
    if !linked_metadata(&fs::symlink_metadata(path)?) {
        return Err(archive_error(format!("not a link: {}", path.display())));
    }
    Ok(LinkNode {
        kind: link_kind(path)?,
        target: fs::read_link(path)?,
    })
}

/// Requires at least one attempt record of the task, and a terminal state on every one. A task
/// without a readable record is unknown.
fn task_attempts_terminated(task: &Path) -> Result<(), CaptureError> {
    use dispatch::host_attempt_state::{HostAttemptState, HostTerminalState};

    fn terminal_field(log: &Path) -> Result<Option<String>, CaptureError> {
        check_archive_path(log)?;
        let text = String::from_utf8_lossy(&fs::read(log)?).into_owned();
        let mut lines = text.lines();
        if lines.next() != Some("GAL-DISPATCH-LOG v1") {
            return Ok(None);
        }
        Ok(Some(
            lines
                .take_while(|line| *line != "---STDOUT---")
                .find_map(|line| line.strip_prefix("terminal_state:"))
                .map(|state| state.trim().to_owned())
                .unwrap_or_default(),
        ))
    }
    let unfinished = || {
        archive_error(format!(
            "task has a nonterminated or undeterminable attempt: {}",
            task.display()
        ))
    };
    check_archive_path(task)?;
    let mut attempts = 0;
    for entry in fs::read_dir(task)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "log") {
            if let Some(state) = terminal_field(&path)? {
                if state.is_empty() || state == "started" {
                    return Err(unfinished());
                }
                attempts += 1;
            }
        }
    }
    let hosts = task.join("host-attempts");
    check_archive_path(&hosts)?;
    if hosts.try_exists()? {
        for entry in fs::read_dir(hosts)? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            check_archive_path(&path)?;
            HostAttemptState::decode_immutable(&fs::read(&path)?).map_err(|_| unfinished())?;
            if path.with_extension("close-claim").try_exists()?
                || terminal_field(&path.with_extension("log.md"))?
                    .and_then(|state| HostTerminalState::parse(&state))
                    .is_none()
            {
                return Err(unfinished());
            }
            attempts += 1;
        }
    }
    if attempts == 0 {
        return Err(unfinished());
    }
    Ok(())
}

/// Accepts a link strictly inside one task's `red-proof` directory once every attempt of that
/// task has terminated. The directory itself and its ancestors must be plain directories.
fn check_auxiliary_link(scope: &Path, path: &Path) -> Result<(), CaptureError> {
    let parts: Vec<_> = path
        .strip_prefix(scope)
        .map(|relative| relative.components().collect())
        .unwrap_or_default();
    match (parts.as_slice(), path.parent()) {
        ([task, auxiliary, _, ..], Some(parent)) if auxiliary.as_os_str() == "red-proof" => {
            check_archive_path(parent)?;
            task_attempts_terminated(&scope.join(task))
        }
        _ => Err(archive_error(format!(
            "archive path contains a link: {}",
            path.display()
        ))),
    }
}

fn archive_error(message: impl Into<String>) -> CaptureError {
    CaptureError(message.into())
}

fn archive_json(value: &Value) -> Result<Vec<u8>, CaptureError> {
    serde_json::to_vec(value).map_err(|error| archive_error(error.to_string()))
}

fn archive_root(common: &Path) -> PathBuf {
    common.join("gal/archive/v1")
}

fn check_archive_path(path: &Path) -> Result<(), CaptureError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, std::path::Component::ParentDir) {
            return Err(archive_error("archive source contains parent traversal"));
        }
        current.push(component);
        if matches!(component, std::path::Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if linked_metadata(&metadata) {
                    return Err(archive_error(format!(
                        "archive path contains a link: {}",
                        current.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn archive_write(path: &Path, bytes: &[u8]) -> Result<(), CaptureError> {
    use std::io::Write;
    check_archive_path(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| archive_error("archive path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn archive_replace(path: &Path, bytes: &[u8]) -> Result<(), CaptureError> {
    check_archive_path(path)?;
    let temporary = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    archive_write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

/// Boundary a legacy closure marker had. Exactly one verifiable proof may match its root, run, and
/// scope, and that proof must have recorded this exact marker and not be revoked. Missing evidence
/// or any second matching proof leaves the boundary unknown.
fn proven_closure_boundary(
    common: &Path,
    marker: &Path,
    bytes: &[u8],
    value: &Value,
) -> Option<String> {
    let root: PathBuf = serde_json::from_value(value["source_worktree"].clone()).ok()?;
    let run = value["run_id"].as_str()?;
    let scope = value["scope"].as_str()?;
    let digest = digest_bytes(bytes);
    let mut found = Vec::new();
    for file in fs::read_dir(archive_root(common).join("proofs")).ok()? {
        let name = file.ok()?.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        let Ok(proof) = read_archive_proof(common, id) else {
            continue;
        };
        if proof.source_worktree == root && proof.run_id == run && proof.scope == scope {
            found.push((id.to_owned(), proof));
        }
    }
    let [(id, proof)] = found.as_slice() else {
        return None;
    };
    let revoked = archive_root(common)
        .join("revoked")
        .join(format!("{id}.json"));
    (proof.closure_markers.get(marker) == Some(&digest) && !revoked.try_exists().ok()?)
        .then(|| proof.boundary.clone())
}

/// Boundary a new marker records. A marker that already closes the whole worktree, including one
/// whose boundary cannot be proven, keeps closing it when the same plan is archived again.
fn closure_boundary_to_record(
    common: &Path,
    marker: &Path,
    requested: &str,
) -> Result<String, CaptureError> {
    check_archive_path(marker)?;
    let bytes = match fs::read(marker) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(requested.into()),
        Err(error) => return Err(error.into()),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| archive_error(error.to_string()))?;
    let recorded = match value.get("boundary") {
        Some(boundary) => boundary.as_str().map(str::to_owned),
        None => proven_closure_boundary(common, marker, &bytes, &value),
    };
    Ok(match recorded.as_deref() {
        Some("pipeline-clean") => requested.into(),
        _ => "worktree-remove".into(),
    })
}

/// Refuses work that a closure marker covers. A `pipeline-clean` marker closes its own plan scope,
/// so another scope and a call without a scope pass. A `pipeline-terminal` marker closes only its
/// own run, so other runs and a call without a run pass. Every other marker, including one whose
/// boundary cannot be proven, closes the whole source worktree.
pub(crate) fn refuse_closed_worktree(
    common: &Path,
    worktree: &Path,
    plan_scope: Option<&str>,
    run: Option<&str>,
) -> Result<(), CaptureError> {
    // The terminal record exists before its marker, so it also covers an interrupted closure.
    if let Some(run) = run {
        refuse_retired_run(common, run)?;
    }
    let root = worktree.canonicalize()?;
    let common = common.canonicalize()?;
    let directory = archive_root(&common).join("closures");
    check_archive_path(&directory)?;
    let files = match fs::read_dir(directory) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for file in files {
        let path = file?.path();
        check_archive_path(&path)?;
        let bytes = fs::read(&path)?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|error| archive_error(error.to_string()))?;
        if value["source_worktree"] != json!(root) {
            continue;
        }
        let boundary = match value.get("boundary") {
            Some(boundary) => boundary.as_str().map(str::to_owned),
            None => proven_closure_boundary(&common, &path, &bytes, &value),
        };
        let archived = value["scope"].as_str().filter(|scope| !scope.is_empty());
        let outside = boundary.as_deref() == Some("pipeline-clean")
            && archived.is_some_and(|archived| plan_scope != Some(archived))
            || boundary.as_deref() == Some(TERMINAL_EVENT)
                && value["run_id"]
                    .as_str()
                    .is_some_and(|retired| run != Some(retired));
        if !outside {
            return Err(archive_error("Closed: source worktree is archived"));
        }
    }
    Ok(())
}

fn archive_context(request: &ArchiveRequest) -> Result<(PathBuf, PathBuf), CaptureError> {
    correction_store_id(&json!(request.run))?;
    check_archive_path(&request.worktree)?;
    let root = request.worktree.canonicalize()?;
    let top = std::process::Command::new("git")
        .current_dir(&root)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !top.status.success()
        || PathBuf::from(String::from_utf8_lossy(&top.stdout).trim()).canonicalize()? != root
    {
        return Err(archive_error("source worktree must be a Git worktree root"));
    }
    let common = super::usage::git_common_dir_in(&root)
        .map_err(archive_error)?
        .canonicalize()?;
    let caller = std::env::current_dir()?;
    if super::usage::git_common_dir_in(&caller)
        .map_err(archive_error)?
        .canonicalize()?
        != common
    {
        return Err(archive_error(
            "source worktree belongs to a different repository",
        ));
    }
    check_archive_path(&archive_root(&common))?;
    Ok((common, root))
}

fn archive_files(
    path: &Path,
    files: &mut BTreeSet<PathBuf>,
    skip_store_locks: bool,
    auxiliary_scope: Option<&Path>,
) -> Result<(), CaptureError> {
    // Classify before any directory test, so a link is never entered.
    if let Some(scope) = auxiliary_scope {
        if fs::symlink_metadata(path).is_ok_and(|metadata| linked_metadata(&metadata)) {
            check_auxiliary_link(scope, path)?;
            read_link_node(path)?;
            files.insert(path.to_path_buf());
            return Ok(());
        }
    }
    check_archive_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            files.insert(path.to_path_buf());
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    if metadata.is_dir() {
        for file in fs::read_dir(path)? {
            let file = file?;
            if !skip_store_locks || file.file_name() != ".lock" {
                archive_files(&file.path(), files, skip_store_locks, auxiliary_scope)?;
            }
        }
    } else if metadata.is_file() {
        files.insert(path.to_path_buf());
    } else {
        return Err(archive_error(format!(
            "unsupported archive source: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Paths that a terminated host attempt manifest may name although the file is gone or replaced.
struct CleanedHostArtifacts {
    snapshot: PathBuf,
    spec: PathBuf,
    /// An abandoned finalize review attempt never wrote its receipt.
    may_lack_receipt: bool,
}

fn cleaned_host_artifacts(
    path: &Path,
    bytes: &[u8],
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<Option<CleanedHostArtifacts>, CaptureError> {
    use dispatch::host_attempt_state::{HostAttemptState, HostTerminalState};

    let scope_dir = root.join(".dev/pipeline").join(scope);
    let Some(parts) = path.strip_prefix(&scope_dir).ok().map(Path::components) else {
        return Ok(None);
    };
    let parts: Vec<_> = parts.map(|part| part.as_os_str()).collect();
    let [task, attempts, filename] = parts.as_slice() else {
        return Ok(None);
    };
    let Some(attempt) = filename
        .to_str()
        .and_then(|name| name.strip_suffix(".json"))
    else {
        return Ok(None);
    };
    if *attempts != "host-attempts" {
        return Ok(None);
    }

    let state = HostAttemptState::decode_immutable(bytes)
        .map_err(|error| archive_error(format!("invalid host attempt manifest: {error}")))?;
    let task_dir = scope_dir.join(task);
    let attempt_dir = task_dir.join(attempts);
    check_archive_path(&state.worktree)?;
    check_archive_path(&state.prompt)?;
    // A finalize review attempt names finalize-review as both task and phase.
    let review = [state.task.as_str(), state.phase.as_str()].map(|name| name == "finalize-review");
    let accepted_phase = match review {
        [true, true] => true,
        [false, false] => matches!(state.phase.as_str(), "implement" | "test" | "audit"),
        _ => false,
    };
    if state.attempt_id != attempt
        || state.task.as_str() != *task
        || state.run_id != run
        || state.mode != "host-subagent"
        || !accepted_phase
        || state.worktree.canonicalize()? != root
        || state.prompt.canonicalize()?
            != root.join(".dev/plans").join(format!("{scope}.prompt.md"))
    {
        return Err(archive_error("host attempt archive identity mismatch"));
    }

    let spec = attempt_dir.join(format!("{attempt}.spec.md"));
    let snapshot = task_dir.join(format!("{}-{}.prompt.bak", state.task, state.phase));
    let log = attempt_dir.join(format!("{attempt}.log.md"));
    for (actual, expected) in [
        (&state.spec_path, &spec),
        (&state.snapshot_path, &snapshot),
        (&state.log_path, &log),
    ] {
        check_archive_path(actual)?;
        if !actual.is_absolute()
            || actual.file_name() != expected.file_name()
            || actual.parent().map(Path::canonicalize).transpose()?
                != expected.parent().map(Path::to_path_buf)
        {
            return Err(archive_error("host attempt archive artifact path mismatch"));
        }
    }

    let claim = path.with_extension("close-claim");
    check_archive_path(&claim)?;
    if claim.try_exists()? {
        return Err(archive_error("host attempt still holds a close claim"));
    }
    let log_text = fs::read_to_string(log)?;
    let mut lines = log_text.lines();
    if lines.next() != Some("GAL-DISPATCH-LOG v1") {
        return Err(archive_error("invalid host attempt archive log"));
    }
    let mut header = BTreeMap::new();
    let mut header_ended = false;
    for line in lines {
        if line == "---STDOUT---" {
            header_ended = true;
            break;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| archive_error("invalid host attempt archive log header"))?;
        if header.insert(key, value.trim()).is_some() {
            return Err(archive_error("duplicate host attempt archive log field"));
        }
    }
    for (key, expected) in [
        ("attempt_id", state.attempt_id.as_str()),
        ("executor", "host-subagent"),
        ("host", state.host.as_str()),
        ("task_id", state.task.as_str()),
        ("phase", state.phase.as_str()),
        ("timestamp_start", state.started_at.as_str()),
    ] {
        if header.get(key).copied() != Some(expected) {
            return Err(archive_error("host attempt archive log identity mismatch"));
        }
    }

    if !header_ended {
        return Err(archive_error(
            "unterminated host attempt archive log header",
        ));
    }
    let terminal = header
        .get("terminal_state")
        .and_then(|state| HostTerminalState::parse(state));
    let terminated = matches!(
        terminal,
        Some(HostTerminalState::Completed | HostTerminalState::Abandoned)
    );
    if review == [true, true] && !terminated {
        return Err(archive_error(
            "finalize review host attempt is not terminated",
        ));
    }
    Ok(terminated.then_some(CleanedHostArtifacts {
        snapshot,
        spec,
        may_lack_receipt: review == [true, true] && terminal == Some(HostTerminalState::Abandoned),
    }))
}

/// Whether `path` is the captured stdout or stderr of a process of a test run, a `stdout.log` or
/// `stderr.log` under the `stages` or `units` folder of a `test-runs` folder. Such a file holds
/// process output, which can name paths that no longer exist, so it registers no pointer.
fn captured_process_output(path: &Path) -> bool {
    let named = path
        .file_name()
        .is_some_and(|name| name == "stdout.log" || name == "stderr.log");
    let mut in_test_runs = false;
    let mut captured = false;
    for component in path.components() {
        let component = component.as_os_str();
        if in_test_runs && (component == "stages" || component == "units") {
            captured = true;
        }
        in_test_runs |= component == "test-runs";
    }
    named && captured
}

fn registered_archive_paths(
    value: &Value,
    root: &Path,
    files: &mut BTreeSet<PathBuf>,
    historical: &mut HistoricalSources,
    removed: &mut RemovedSources<'_>,
    cleaned: Option<&CleanedHostArtifacts>,
) -> Result<(), CaptureError> {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if matches!(
                    key.as_str(),
                    "receipt_path"
                        | "spec_path"
                        | "stdout_path"
                        | "stderr_path"
                        | "output_path"
                        | "manifest_path"
                        | "task_spec_path"
                        | "source_path"
                        | "log_path"
                        | "log_ptr"
                        | "snapshot_path"
                        | "binding_path"
                ) {
                    if let Some(path) = value.as_str().filter(|path| !path.is_empty()) {
                        let path = removed.locate(root, path);
                        let recorded = key
                            .strip_suffix("_path")
                            .and_then(|key| fields.get(&format!("{key}_sha256")))
                            .and_then(Value::as_str);
                        if removed.refer(&path, recorded)? {
                            continue;
                        }
                        check_archive_path(&path)?;
                        let embedded_receipt = key == "receipt_path"
                            && fields
                                .get("receipt_text")
                                .and_then(Value::as_str)
                                .is_some_and(|text| {
                                    fields.get("receipt_sha256").and_then(Value::as_str)
                                        == Some(digest_bytes(text.as_bytes()).as_str())
                                });
                        // Only this manifest's own receipt pointer reaches here with `cleaned`.
                        if key == "receipt_path"
                            && cleaned.is_some_and(|cleaned| cleaned.may_lack_receipt)
                            && fs::symlink_metadata(&path)
                                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        {
                            continue;
                        }
                        let cleaned_path = match (key.as_str(), cleaned) {
                            ("snapshot_path", Some(cleaned)) => Some(&cleaned.snapshot),
                            ("spec_path", Some(cleaned)) => Some(&cleaned.spec),
                            _ => None,
                        };
                        if let Some(cleaned_path) = cleaned_path {
                            match fs::symlink_metadata(&path) {
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    files.insert(cleaned_path.clone());
                                    continue;
                                }
                                Err(error) => return Err(error.into()),
                                // A later attempt of the same task and phase overwrites the
                                // shared snapshot. Its current bytes are archived as a live
                                // source, and the manifest keeps the earlier digest.
                                Ok(metadata) => {
                                    if key == "snapshot_path"
                                        && metadata.is_file()
                                        && recorded.is_some_and(|expected| {
                                            fs::read(&path)
                                                .is_ok_and(|bytes| digest_bytes(&bytes) != expected)
                                        })
                                    {
                                        files.insert(path.canonicalize()?);
                                        continue;
                                    }
                                }
                            }
                        }
                        if !path.is_file() && !embedded_receipt {
                            return Err(archive_error(format!(
                                "uncovered registered source: {}",
                                path.display()
                            )));
                        }
                        let hash_key = key.strip_suffix("_path").map(|key| format!("{key}_sha256"));
                        if let Some(expected) = hash_key
                            .as_ref()
                            .and_then(|key| fields.get(key))
                            .and_then(Value::as_str)
                        {
                            if !embedded_receipt && digest_bytes(&fs::read(&path)?) != expected {
                                return Err(archive_error(format!(
                                    "registered source digest mismatch: {}",
                                    path.display()
                                )));
                            }
                        }
                        let path = if path.exists() {
                            path.canonicalize()?
                        } else {
                            path
                        };
                        if embedded_receipt {
                            if let Some(text) = fields.get("receipt_text").and_then(Value::as_str) {
                                historical.insert(
                                    (path.clone(), digest_bytes(text.as_bytes())),
                                    text.as_bytes().to_vec(),
                                );
                            }
                        }
                        files.insert(path);
                    }
                } else if matches!(key.as_str(), "required_receipts" | "registered_sources") {
                    if let Some(paths) = value.as_array() {
                        for path in paths {
                            if let Some(path) = path.as_str() {
                                let path = removed.locate(root, path);
                                check_archive_path(&path)?;
                                // Older transition records require the transient checkpoint
                                // receipt. Only that file, listed there and absent, is skipped.
                                if key == "required_receipts"
                                    && path.file_name()
                                        == Some("orchestrator-receipt.json".as_ref())
                                    && fs::symlink_metadata(&path).is_err_and(|error| {
                                        error.kind() == std::io::ErrorKind::NotFound
                                    })
                                {
                                    continue;
                                }
                                if removed.refer(&path, None)? {
                                    continue;
                                }
                                if !path.is_file() {
                                    return Err(archive_error(format!(
                                        "uncovered registered source: {}",
                                        path.display()
                                    )));
                                }
                                files.insert(path.canonicalize()?);
                            }
                        }
                    }
                }
                registered_archive_paths(value, root, files, historical, removed, None)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                registered_archive_paths(value, root, files, historical, removed, None)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Which scope the receipts of an operation without a run name. `Some(true)` names this scope,
/// `Some(false)` only another one, and `None` records no receipt.
fn unbound_operation_receipt_claim(
    records: &[EvidenceRecord],
    operation_id: &str,
    root: &Path,
    scope: &str,
) -> Option<bool> {
    let pipeline_root = root.join(dispatch::dispatch::PIPELINE_ROOT);
    let mut claim = None;
    for record in records.iter().filter(|record| {
        record.operation_id == operation_id
            && matches!(
                record.source_kind.as_str(),
                "gate-result" | "verification-expected"
            )
    }) {
        let Some(path) = record.content["receipt_path"].as_str() else {
            continue;
        };
        let path = Path::new(path);
        if path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            continue;
        }
        let path = root.join(path);
        let Some(base) = path.ancestors().find(|ancestor| {
            ancestor.ends_with(dispatch::dispatch::PIPELINE_ROOT)
                && ancestor.canonicalize().ok().as_deref() == Some(&pipeline_root)
        }) else {
            continue;
        };
        let Ok(relative) = path.strip_prefix(base) else {
            continue;
        };
        let mut components = relative.components();
        if let (Some(std::path::Component::Normal(receipt_scope)), Some(_)) =
            (components.next(), components.next())
        {
            if receipt_scope == scope {
                return Some(true);
            }
            claim = Some(false);
        }
    }
    claim
}

fn archive_evidence_entries(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut selected = BTreeSet::from([
        run.to_owned(),
        scope_entry(
            &root
                .join(".dev/pipeline")
                .join(scope)
                .join("preflight.receipt.md"),
        ),
    ]);
    for record in entries(&store, run)? {
        if let Ok(entry) = entry_id(&record.operation_id) {
            selected.insert(entry);
        }
    }
    for directory in fs::read_dir(common.join("gal/evidence/v1"))? {
        let directory = directory?;
        let name = directory.file_name().to_string_lossy().into_owned();
        if !name.starts_with("entry-") || !directory.file_type()?.is_dir() {
            continue;
        }
        check_archive_path(&directory.path())?;
        let records = entries(&store, &name)?;
        for record in &records {
            if record.source_kind != "operation-begin" {
                continue;
            }
            // Only a receipt inside this scope attributes an operation that names no run.
            if record.content["run_id"].as_str() == Some(run)
                || (unbound_in_worktree(record, root)
                    && unbound_operation_receipt_claim(&records, &record.operation_id, root, scope)
                        == Some(true))
            {
                selected.insert(name.clone());
            }
        }
    }
    Ok(selected)
}

fn unbound_in_worktree(record: &EvidenceRecord, root: &Path) -> bool {
    record.content["run_id"].is_null()
        && record.content["worktree"]
            .as_str()
            .is_some_and(|path| Path::new(path).canonicalize().ok().as_deref() == Some(root))
}

/// Operations of this worktree that name no run and no other scope. Archive does not include their
/// evidence, but their writers must still have stopped.
fn unclaimed_writer_entries(
    common: &Path,
    root: &Path,
    scope: &str,
) -> Result<BTreeSet<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut unclaimed = BTreeSet::new();
    let directories = match fs::read_dir(common.join("gal/evidence/v1")) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(unclaimed),
        Err(error) => return Err(error.into()),
    };
    for directory in directories {
        let directory = directory?;
        let name = directory.file_name().to_string_lossy().into_owned();
        if !name.starts_with("entry-") || !directory.file_type()?.is_dir() {
            continue;
        }
        check_archive_path(&directory.path())?;
        let records = entries(&store, &name)?;
        if records.iter().any(|record| {
            record.source_kind == "operation-begin"
                && unbound_in_worktree(record, root)
                && unbound_operation_receipt_claim(&records, &record.operation_id, root, scope)
                    != Some(false)
        }) {
            unclaimed.insert(name);
        }
    }
    Ok(unclaimed)
}

fn archive_writers_stopped(
    common: &Path,
    selected: &BTreeSet<String>,
    root: &Path,
    scope: &str,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut writers = unclaimed_writer_entries(common, root, scope)?;
    writers.extend(selected.iter().cloned());
    for entry in &writers {
        let records = entries(&store, entry)?;
        for record in records
            .iter()
            .filter(|record| record.source_kind == "operation-begin")
        {
            if records.iter().any(|other| {
                other.operation_id == record.operation_id
                    && matches!(
                        other.source_kind.as_str(),
                        "operation-end" | "operation-interrupted"
                    )
            }) {
                continue;
            }
            let operation_entry = entry_id(&record.operation_id)?;
            if store
                .read(&operation_entry, &format!("{}-end", record.operation_id))
                .is_ok()
                || store
                    .read(
                        &operation_entry,
                        &format!("{}-interrupted", record.operation_id),
                    )
                    .is_ok()
            {
                continue;
            }
            return Err(archive_error(format!(
                "active writer: {}",
                record.operation_id
            )));
        }
    }
    let leases = root
        .join(dispatch::dispatch::LEASE_ROOT)
        .join("prompt-writers");
    check_archive_path(&leases)?;
    if leases.exists() {
        for file in fs::read_dir(leases)? {
            let path = file?.path();
            check_archive_path(&path)?;
            let text = fs::read_to_string(path)?;
            for line in text.lines().filter_map(|line| line.strip_prefix("prompt=")) {
                let prompt = Path::new(line);
                if super::dispatch::resolve_scope(prompt).ok().as_deref() == Some(scope) {
                    return Err(archive_error("active prompt writer lease"));
                }
            }
        }
    }
    let coordinator = root
        .join(".dev/pipeline")
        .join(scope)
        .join("coordinator.json");
    if coordinator.exists() {
        check_archive_path(&coordinator)?;
        let state: Value = serde_json::from_slice(&fs::read(coordinator)?)
            .map_err(|error| archive_error(error.to_string()))?;
        if state
            .get("active_attempt")
            .is_some_and(|value| !value.is_null())
            || state
                .get("active_attempt_id")
                .is_some_and(|value| !value.is_null())
        {
            return Err(archive_error("active coordinator writer"));
        }
    }
    Ok(())
}

fn archive_primary_files(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    selected: &BTreeSet<String>,
) -> Result<BTreeSet<PathBuf>, CaptureError> {
    let mut files = BTreeSet::new();
    for path in [
        format!(".dev/plans/{scope}.md"),
        format!(".dev/plans/{scope}.prompt.md"),
        ".dev/mistake-register.md".into(),
        ".dev/pipeline/usage-gap".into(),
    ] {
        archive_files(&root.join(path), &mut files, false, None)?;
    }
    let runtime = root.join(".dev/pipeline").join(scope);
    archive_files(&runtime, &mut files, false, Some(&runtime))?;
    archive_files(
        &common.join("gal/usage/v1").join(run),
        &mut files,
        true,
        None,
    )?;
    for entry in selected {
        archive_files(
            &common.join("gal/evidence/v1").join(entry),
            &mut files,
            true,
            None,
        )?;
    }
    Ok(files)
}

/// Rebuilds a recorded plan or prompt version from a committed blob with the same digest.
fn committed_source_version(
    root: &Path,
    path: &Path,
    expected: &str,
    git_base: Option<&str>,
) -> Option<Vec<u8>> {
    let relative = path.strip_prefix(root).ok()?.to_str()?.replace('\\', "/");
    let mut revisions = Vec::new();
    let range = match git_base {
        Some(base) => {
            if !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let base = cleanup_revision(root, base)?;
            let range = format!("{base}..HEAD");
            revisions.push(base);
            range
        }
        None => "HEAD".into(),
    };
    let pathspec = format!(":(literal){relative}");
    let log = cleanup_git(
        root,
        &[
            "log",
            "--full-history",
            "--format=%H",
            &range,
            "--",
            &pathspec,
        ],
    )?;
    revisions.extend(String::from_utf8_lossy(&log).lines().map(str::to_owned));
    revisions.into_iter().find_map(|revision| {
        cleanup_git(
            root,
            &["cat-file", "blob", &format!("{revision}:{relative}")],
        )
        .filter(|bytes| digest_bytes(bytes) == expected)
    })
}

/// Collects the plan and prompt versions one run or criterion manifest record names. Each version
/// must come from its recorded snapshot, the identical current file, or a committed blob.
fn recorded_source_versions(
    content: &Value,
    root: &Path,
    git_base: Option<&str>,
    files: &mut BTreeSet<PathBuf>,
    historical: &mut HistoricalSources,
    missing: &mut BTreeSet<String>,
    removed: &mut RemovedSources<'_>,
) -> Result<(), CaptureError> {
    for kind in ["source", "prompt"] {
        let (Some(path), Some(expected)) = (
            content[format!("{kind}_path")]
                .as_str()
                .filter(|path| !path.is_empty()),
            content[format!("{kind}_sha256")].as_str(),
        ) else {
            continue;
        };
        let mut path = removed.locate(root, path);
        if removed.refer(&path, Some(expected))? {
            continue;
        }
        check_archive_path(&path)?;
        if path.exists() {
            path = path.canonicalize()?;
        }
        let matches = |text: &str| digest_bytes(text.as_bytes()) == expected;
        let snapshot = format!("{kind}_snapshot");
        let bytes = if let Some(text) = content[&snapshot].as_str() {
            if !matches(text) {
                return Err(archive_error(format!(
                    "historical source snapshot mismatch: {}",
                    path.display()
                )));
            }
            Some(text.as_bytes().to_vec())
        } else {
            content["documentation_binding"][&snapshot]
                .as_str()
                .filter(|text| matches(text))
                .map(|text| text.as_bytes().to_vec())
                .or_else(|| {
                    fs::read(&path)
                        .ok()
                        .filter(|bytes| digest_bytes(bytes) == expected)
                })
                .or_else(|| committed_source_version(root, &path, expected, git_base))
        };
        match bytes {
            Some(bytes) => {
                files.insert(path.clone());
                historical.insert((path, expected.to_owned()), bytes);
            }
            None => {
                missing.insert(format!("{} sha256 {expected}", path.display()));
            }
        }
    }
    Ok(())
}

/// What one archive collects. `referenced` items come unchanged from the prior proof.
struct CollectedSources {
    files: BTreeSet<PathBuf>,
    historical: HistoricalSources,
    referenced: Vec<ArchivedSource>,
}

/// The path without the Windows verbatim prefix, so recorded and archived spellings compare.
fn comparable_path(path: &Path) -> PathBuf {
    path.to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .map_or_else(|| path.to_path_buf(), PathBuf::from)
}

fn removed_source_path(prior: &ArchiveProof, path: &Path) -> bool {
    comparable_path(path).starts_with(comparable_path(&prior.source_worktree))
        && !prior.source_worktree.exists()
}

/// Whether a proof holds the bytes of an item, itself or through its verified bodies.
fn holds_source(proof: &ArchiveProof, source: &ArchivedSource) -> bool {
    source.content.is_some()
        || proof.schema_version == BOUNDARY_SCHEMA && source.original_sha256.is_some()
}

/// The prior item that stands for a path of the removed source worktree. A recorded digest must
/// match an item of the prior proof, current or earlier.
fn prior_source<'a>(
    prior: &'a ArchiveProof,
    path: &Path,
    expected: Option<&str>,
) -> Option<&'a ArchivedSource> {
    let path = comparable_path(path);
    prior.archive_set.iter().find(|source| {
        comparable_path(&source.path) == path
            && holds_source(prior, source)
            && match expected {
                Some(expected) => source.original_sha256.as_deref() == Some(expected),
                None => source.class == SourceClass::Live,
            }
    })
}

/// Collects references into the prior proof for paths of the removed source worktree. Such a path
/// is never read and its archived bytes are never redacted again.
struct RemovedSources<'a> {
    prior: Option<&'a ArchiveProof>,
    referenced: BTreeMap<(PathBuf, &'static str, Option<String>), ArchivedSource>,
    /// Set while reading a record that the removed worktree wrote, whose relative paths belong
    /// to that worktree.
    origin: Option<PathBuf>,
}

/// Key label of a terminal ZIP member that no record has named yet. It is never a proof source.
const ARCHIVED_CANDIDATE: &str = "terminal-zip-member";

impl RemovedSources<'_> {
    /// Notes whether the record is one the prior proof already holds unchanged.
    fn enter_record(&mut self, record: &Path, bytes: &[u8]) {
        let digest = digest_bytes(bytes);
        self.origin = self
            .prior
            .filter(|prior| !prior.source_worktree.exists())
            .filter(|prior| prior_source(prior, record, Some(&digest)).is_some())
            .map(|prior| prior.source_worktree.clone());
    }

    /// Resolves a recorded path against the worktree that wrote it.
    fn locate(&self, root: &Path, recorded: &str) -> PathBuf {
        match &self.origin {
            Some(origin) if Path::new(recorded).is_relative() => origin.join(recorded),
            _ => root.join(recorded),
        }
    }

    /// Returns whether another verified archive answers for the path. An absent runtime file
    /// that the terminal ZIP lists with the recorded digest is covered by it. A path of the
    /// removed worktree that the prior proof does not hold with the recorded digest refuses.
    fn refer(&mut self, path: &Path, expected: Option<&str>) -> Result<bool, CaptureError> {
        let archived = self
            .referenced
            .iter()
            .find(|((member, label, digest), _)| {
                *label == ARCHIVED_CANDIDATE
                    && comparable_path(member) == comparable_path(path)
                    && expected.is_none_or(|expected| digest.as_deref() == Some(expected))
            })
            .map(|(_, source)| source.clone());
        if let Some(source) = archived {
            if fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                self.referenced.insert(
                    (
                        source.path.clone(),
                        source.class.label(),
                        source.original_sha256.clone(),
                    ),
                    source,
                );
                return Ok(true);
            }
        }
        let Some(prior) = self.prior.filter(|prior| removed_source_path(prior, path)) else {
            return Ok(false);
        };
        let source = prior_source(prior, path, expected).ok_or_else(|| {
            archive_error(format!(
                "removed source is not in the prior proof: {}",
                path.display()
            ))
        })?;
        self.referenced.insert(
            (
                source.path.clone(),
                source.class.label(),
                source.original_sha256.clone(),
            ),
            source.clone(),
        );
        Ok(true)
    }
}
/// Sources that a proof refers to without reading them, by path, class label and digest.
type ReferencedSources = BTreeMap<(PathBuf, &'static str, Option<String>), ArchivedSource>;

/// The runtime files of the source worktree that the verified terminal ZIP holds, as candidate
/// digest-only sources. Only a run with a success handoff and a verified ZIP, archived at this
/// worktree, has any.
fn terminal_coverage(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<ReferencedSources, CaptureError> {
    let mut covered = BTreeMap::new();
    let Some(terminal) = boundary_terminal_archive(common, root, run, scope)? else {
        return Ok(covered);
    };
    if terminal["source_worktree"] != json!(root) {
        return Ok(covered);
    }
    let selection = saved_selection(common, run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    let runtime = comparable_path(&root.join(".dev").join("pipeline"));
    for item in selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?
        .values()
    {
        for origin in item["origins"].as_array().into_iter().flatten() {
            let (Some(path), Some(original), Some(length)) = (
                origin["recipe"]["file"].as_str(),
                origin["original_sha256"].as_str(),
                origin["original_length"].as_u64(),
            ) else {
                continue;
            };
            let path = Path::new(path);
            let key = comparable_path(path);
            let plain = key
                .components()
                .all(|part| part != std::path::Component::ParentDir);
            if !plain || !key.starts_with(&runtime) {
                continue;
            }
            let source = ArchivedSource {
                class: SourceClass::Live,
                path: path.to_path_buf(),
                original_sha256: Some(original.to_owned()),
                original_length: usize::try_from(length)
                    .map_err(|_| archive_error("archived length is out of range"))?,
                content: None,
                archived_sha256: item["sha256"].as_str().map(str::to_owned),
            };
            covered.insert(
                (
                    source.path.clone(),
                    ARCHIVED_CANDIDATE,
                    source.original_sha256.clone(),
                ),
                source,
            );
        }
    }
    Ok(covered)
}

/// Returns the current files in scope and, for schema 2, every recorded earlier version. Schema 1
/// keeps the original rule that each recorded digest matches the current file.
fn archive_source_files(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    selected: &BTreeSet<String>,
    schema: u32,
    prior: Option<&ArchiveProof>,
) -> Result<CollectedSources, CaptureError> {
    let mut files = archive_primary_files(common, root, run, scope, selected)?;
    let mut historical = HistoricalSources::new();
    let mut missing = BTreeSet::new();
    let mut removed = RemovedSources {
        prior,
        referenced: terminal_coverage(common, root, run, scope)?,
        origin: None,
    };
    let git_base = match EvidenceStore::open(common)?.read(run, "run") {
        Ok(record) => record.content["git_base"]
            .as_str()
            .filter(|base| *base != "unknown")
            .map(str::to_owned),
        Err(pipeline::usage::StoreError::NotFound(_)) => None,
        Err(error) => return Err(error.into()),
    };
    let mut inspected = BTreeSet::new();
    loop {
        let pending: Vec<_> = files.difference(&inspected).cloned().collect();
        if pending.is_empty() {
            break;
        }
        for path in pending {
            inspected.insert(path.clone());
            let store_manifest = path.to_string_lossy().ends_with(".manifest.json")
                && (path.starts_with(common.join("gal/evidence/v1"))
                    || path.starts_with(common.join("gal/usage/v1")));
            if fs::symlink_metadata(&path).is_ok_and(|metadata| linked_metadata(&metadata)) {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                let parsed = if captured_process_output(&path) {
                    None
                } else {
                    serde_json::from_slice::<Value>(&bytes).ok()
                };
                if let Some(mut value) = parsed {
                    removed.enter_record(&path, &bytes);
                    if store_manifest {
                        let id = value["record_id"]
                            .as_str()
                            .ok_or_else(|| archive_error("malformed source manifest"))?;
                        correction_store_id(&json!(id))?;
                        let record_path = path.with_file_name(format!("{id}.record.json"));
                        check_archive_path(&record_path)?;
                        if value["digest"].as_str()
                            != Some(digest_bytes(&fs::read(&record_path)?).as_str())
                        {
                            return Err(archive_error("source manifest digest mismatch"));
                        }
                    }
                    if let Some(cleaned) = cleaned_host_artifacts(&path, &bytes, root, run, scope)?
                    {
                        let state = std::mem::take(&mut value["state"]);
                        registered_archive_paths(
                            &state,
                            root,
                            &mut files,
                            &mut historical,
                            &mut removed,
                            Some(&cleaned),
                        )?;
                    }
                    if schema >= ARCHIVE_SCHEMA
                        && store_manifest_record(common, &path)
                        && matches!(
                            value["source_kind"].as_str(),
                            Some("run" | "criterion-manifest")
                        )
                    {
                        recorded_source_versions(
                            &value["content"],
                            root,
                            git_base.as_deref(),
                            &mut files,
                            &mut historical,
                            &mut missing,
                            &mut removed,
                        )?;
                        // The recorded version is verified above, not against the current file.
                        if let Some(content) = value["content"].as_object_mut() {
                            content.remove("source_sha256");
                        }
                    }
                    registered_archive_paths(
                        &value,
                        root,
                        &mut files,
                        &mut historical,
                        &mut removed,
                        None,
                    )?;
                } else if store_manifest {
                    return Err(archive_error("malformed source manifest"));
                }
            }
        }
    }
    if files
        .iter()
        .any(|path| path.starts_with(archive_root(common)))
    {
        return Err(archive_error("archive proof cannot include itself"));
    }
    if !missing.is_empty() {
        return Err(archive_error(format!(
            "missing historical source versions: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    if schema < ARCHIVE_SCHEMA {
        historical.clear();
    }
    Ok(CollectedSources {
        files,
        historical,
        referenced: removed
            .referenced
            .into_iter()
            .filter(|((_, label, _), _)| *label != ARCHIVED_CANDIDATE)
            .map(|(_, source)| source)
            .collect(),
    })
}

fn store_manifest_record(common: &Path, path: &Path) -> bool {
    path.starts_with(common.join("gal/evidence/v1"))
        && path.to_string_lossy().ends_with(".record.json")
}

fn archive_redact(text: &str) -> String {
    let mut text = text.to_owned();
    let mut secrets: Vec<_> = std::env::vars()
        .filter(|(key, value)| {
            let key = key.to_ascii_uppercase();
            !value.is_empty()
                && (key.ends_with("_TOKEN")
                    || key.ends_with("_SECRET")
                    || key.ends_with("_PASSWORD")
                    || key.ends_with("_API_KEY")
                    || key == "GAL_ARCHIVE_KNOWN_SECRET")
        })
        .map(|(_, value)| value)
        .collect();
    secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for secret in secrets {
        text = text.replace(&secret, "<redacted>");
    }
    let headers =
        regex::Regex::new(r"(?im)(authorization\s*[:=]\s*|proxy-authorization\s*[:=]\s*)[^\r\n]+")
            .expect("constant redaction regex");
    text = headers.replace_all(&text, "${1}<redacted>").into_owned();
    let credentials = regex::Regex::new(r#"(?i)((?:[a-z0-9_]*[_-])?(?:api[_-]?key|token|secret|password|passwd)[\"']?\s*[:=]\s*[\"']?)[^\s\"',;}]+"#).expect("constant redaction regex");
    text = credentials
        .replace_all(&text, "${1}<redacted>")
        .into_owned();
    let flags = regex::Regex::new(
        r#"(?i)(--(?:api[-_]?key|token|secret|password|authorization)(?:=|\s+)[\"']?)[^\s\"']+"#,
    )
    .expect("constant redaction regex");
    text = flags.replace_all(&text, "${1}<redacted>").into_owned();
    let tokens = regex::Regex::new(r"\b(?:sk-[A-Za-z0-9_-]+|gh[pousr]_[A-Za-z0-9_]+)\b")
        .expect("constant redaction regex");
    tokens.replace_all(&text, "<redacted>").into_owned()
}

fn redact_archive_value(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let key = key.to_ascii_lowercase().replace('-', "_");
                if matches!(
                    key.as_str(),
                    "authorization"
                        | "proxy_authorization"
                        | "token"
                        | "secret"
                        | "password"
                        | "passwd"
                        | "api_key"
                        | "apikey"
                ) || key.ends_with("_api_key")
                    || key.ends_with("_secret")
                    || key.ends_with("_password")
                    || key.ends_with("_token")
                {
                    *value = json!("<redacted>");
                } else {
                    redact_archive_value(value);
                }
            }
        }
        Value::Array(values) => {
            let bytes: Option<Vec<u8>> = values
                .iter()
                .map(|value| value.as_u64().and_then(|value| u8::try_from(value).ok()))
                .collect();
            if let Some(text) = bytes.and_then(|bytes| String::from_utf8(bytes).ok()) {
                let redacted = archive_redact(&text);
                if redacted != text {
                    *values = redacted.bytes().map(|byte| json!(byte)).collect();
                    return;
                }
            }
            let mut secret_argument = false;
            for value in values {
                if secret_argument {
                    *value = json!("<redacted>");
                    secret_argument = false;
                    continue;
                }
                secret_argument = value.as_str().is_some_and(|arg| {
                    matches!(
                        arg.to_ascii_lowercase().as_str(),
                        "--api-key"
                            | "--api_key"
                            | "--token"
                            | "--secret"
                            | "--password"
                            | "--authorization"
                    )
                });
                redact_archive_value(value);
            }
        }
        Value::String(text) => *text = archive_redact(text),
        _ => {}
    }
}

fn archived_source(
    class: SourceClass,
    path: &Path,
    bytes: &[u8],
) -> Result<ArchivedSource, CaptureError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| archive_error(format!("non-text archive source: {}", path.display())))?;
    let content = if let Ok(mut value) = serde_json::from_str::<Value>(text) {
        redact_archive_value(&mut value);
        String::from_utf8(archive_json(&value)?)
            .map_err(|error| archive_error(error.to_string()))?
    } else {
        archive_redact(text)
    };
    Ok(ArchivedSource {
        class,
        path: path.to_path_buf(),
        original_sha256: Some(digest_bytes(bytes)),
        original_length: bytes.len(),
        archived_sha256: Some(digest_bytes(content.as_bytes())),
        content: Some(content),
    })
}

fn read_archive_sources(collected: &CollectedSources) -> Result<Vec<ArchivedSource>, CaptureError> {
    let CollectedSources {
        files,
        historical,
        referenced,
    } = collected;
    let live = files.iter().map(|path| {
        if fs::symlink_metadata(path).is_ok_and(|metadata| linked_metadata(&metadata)) {
            if let Some(parent) = path.parent() {
                check_archive_path(parent)?;
            }
            return read_link_node(path)?.archived(path);
        }
        check_archive_path(path)?;
        match fs::read(path) {
            Ok(bytes) => archived_source(SourceClass::Live, path, &bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ArchivedSource {
                class: SourceClass::Live,
                path: path.clone(),
                original_sha256: None,
                original_length: 0,
                content: None,
                archived_sha256: None,
            }),
            Err(error) => Err(error.into()),
        }
    });
    let earlier = historical
        .iter()
        .map(|((path, _), bytes)| archived_source(SourceClass::Historical, path, bytes));
    live.chain(earlier)
        .chain(referenced.iter().cloned().map(Ok))
        .collect()
}

/// Source identities that must stay unchanged. Archived digests depend on the redaction of the
/// archiving process, so a later re-read compares originals only.
fn original_identities(sources: &[ArchivedSource]) -> Vec<(&str, &Path, Option<&str>, usize)> {
    sources
        .iter()
        .map(|source| {
            (
                source.class.label(),
                source.path.as_path(),
                source.original_sha256.as_deref(),
                source.original_length,
            )
        })
        .collect()
}

fn source_set_digest(schema: u32, sources: &[ArchivedSource]) -> Result<String, CaptureError> {
    let identities: Vec<_> = sources
        .iter()
        .map(|source| {
            if schema < ARCHIVE_SCHEMA {
                json!([source.path, source.original_sha256, source.original_length])
            } else {
                json!([
                    source.class.label(),
                    source.path,
                    source.original_sha256,
                    source.original_length,
                    source.archived_sha256
                ])
            }
        })
        .collect();
    Ok(digest_bytes(&archive_json(&json!(identities))?))
}
fn close_evidence_entry(common: &Path, entry: &str) -> Result<PathBuf, CaptureError> {
    correction_store_id(&json!(entry))?;
    let directory = common.join("gal/evidence/v1").join(entry);
    check_archive_path(&directory)?;
    fs::create_dir_all(&directory)?;
    check_archive_path(&directory.join(".lock"))?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(".lock"))?;
    file.try_lock_exclusive()
        .map_err(|_| archive_error("active evidence writer"))?;
    let marker = directory.join(".closed");
    check_archive_path(&marker)?;
    if !marker.exists() {
        archive_write(&marker, b"closed\n")?;
    }
    Ok(marker)
}

fn archive_writer_lock(directory: &Path) -> Result<Option<fs::File>, CaptureError> {
    check_archive_path(directory)?;
    if !directory.exists() {
        return Ok(None);
    }
    let path = directory.join(".lock");
    check_archive_path(&path)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.try_lock_exclusive()
        .map_err(|_| archive_error("active source writer"))?;
    Ok(Some(file))
}

fn archive_operation_lock(common: &Path) -> Result<fs::File, CaptureError> {
    let path = common.join("gal/evidence/v1/.operation-lock");
    check_archive_path(&path)?;
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| archive_error("missing operation lock parent"))?,
    )?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.try_lock_exclusive()
        .map_err(|_| archive_error("active operation writer"))?;
    Ok(file)
}

fn read_archive_proof(common: &Path, id: &str) -> Result<ArchiveProof, CaptureError> {
    correction_digest(&json!(id))?;
    let path = archive_root(common)
        .join("proofs")
        .join(format!("{id}.json"));
    check_archive_path(&path)?;
    let bytes = fs::read(path)?;
    if digest_bytes(&bytes) != id {
        return Err(archive_error("archive proof digest mismatch"));
    }
    let proof = ArchiveProof::from_value(
        serde_json::from_slice(&bytes).map_err(|error| archive_error(error.to_string()))?,
    )?;
    if source_set_digest(proof.schema_version, &proof.archive_set)? != proof.source_set_id {
        return Err(archive_error("archive manifest mismatch"));
    }
    for source in &proof.archive_set {
        if proof.schema_version == BOUNDARY_SCHEMA && source.content.is_none() {
            continue;
        }
        if source
            .content
            .as_ref()
            .map(|content| digest_bytes(content.as_bytes()))
            != source.archived_sha256
        {
            return Err(archive_error("unreadable archive content"));
        }
    }
    Ok(proof)
}

/// The one validation of a worktree archive proof that a main closeout builds on. Archive,
/// verify, and cleanup apply the same rules.
fn validated_prior_proof(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    id: &str,
) -> Result<ArchiveProof, CaptureError> {
    let prior = read_archive_proof(common, id)?;
    if prior.boundary != "worktree-remove" || prior.run_id != run || prior.scope != scope {
        return Err(archive_error(
            "prior proof boundary, run, or scope mismatch",
        ));
    }
    if prior.source_worktree == root {
        return Err(archive_error(
            "prior proof was not taken from a separate source worktree",
        ));
    }
    let revoked = archive_root(common)
        .join("revoked")
        .join(format!("{id}.json"));
    check_archive_path(&revoked)?;
    if revoked.exists() {
        return Err(archive_error("prior proof revoked"));
    }
    let verified = archive_root(common)
        .join("verified")
        .join(format!("{id}.json"));
    check_archive_path(&verified)?;
    if !verified.is_file() {
        return Err(archive_error("prior proof has not been verified"));
    }
    let verified: Value = serde_json::from_slice(&fs::read(verified)?)
        .map_err(|error| archive_error(error.to_string()))?;
    if verified != verified_record(id, &prior) {
        return Err(archive_error("prior proof verification does not match"));
    }
    if prior.closure_markers.is_empty() {
        return Err(archive_error("prior proof records no closure"));
    }
    for (path, digest) in &prior.closure_markers {
        if !path.starts_with(common) {
            return Err(archive_error(
                "prior proof belongs to another Git common directory",
            ));
        }
        check_archive_path(path)?;
        if digest_bytes(&fs::read(path)?) != *digest {
            return Err(archive_error("prior proof closure changed"));
        }
    }
    Ok(prior)
}

/// The record a successful verification of a proof writes.
fn verified_record(id: &str, proof: &ArchiveProof) -> Value {
    json!({"archive_proof_id":id,"source_set_id":proof.source_set_id,
        "terminal_operation_id":proof.terminal_operation_id,"status":"verified",
        "boundary":proof.boundary,"run_id":proof.run_id,"source_worktree":proof.source_worktree})
}

/// Binds an archive of `root` to its run. A bound run keeps the local association. A root
/// without any association needs a valid worktree proof of the same run and scope.
fn closeout_prior_proof(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
    prior: Option<&str>,
) -> Result<Option<ArchiveProof>, CaptureError> {
    let receipt = root
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");
    let association = resolve_run(common, &receipt);
    let prior = prior
        .map(|id| validated_prior_proof(common, root, run, scope, id))
        .transpose()?;
    // A retired run resolves nowhere. Its terminal ZIP and handoff bind the boundary instead.
    if let Some(terminal) = boundary_terminal_archive(common, root, run, scope)? {
        let bound = match &prior {
            Some(prior) => boundary_archive_identity(common, prior)?.as_ref() == Some(&terminal),
            None => terminal["source_worktree"] == json!(root),
        };
        let free = match &association {
            RunAssociation::None => true,
            RunAssociation::Bound(bound) => bound == run,
            RunAssociation::Unknown => false,
        };
        if !bound || !free {
            return Err(archive_error("run association mismatch or unknown"));
        }
        return Ok(prior);
    }
    match association {
        RunAssociation::Bound(bound) if bound == run => Ok(prior),
        RunAssociation::None if prior.is_some() => Ok(prior),
        _ => Err(archive_error("run association mismatch or unknown")),
    }
}

/// The terminal ZIP and success handoff that every finalize boundary of a retired run reuses.
/// `None` is a run of a known old generation, which keeps its full proofs. A retired run that
/// misses its ZIP or handoff is an error.
fn boundary_terminal_archive(
    common: &Path,
    root: &Path,
    run: &str,
    scope: &str,
) -> Result<Option<Value>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let selection = saved_selection(common, run)?;
    let Some(terminal) = retired_record(&store, run)? else {
        // Only an ended run has a selection, so its terminal record was removed.
        return match selection {
            Some(_) => Err(archive_error("the success handoff is missing")),
            None => Ok(None),
        };
    };
    let terminal = terminal.content;
    let handoff = &terminal["handoff"];
    if terminal["outcome"] != "goal-verified" || !handoff.is_object() {
        return Err(archive_error("the retired run has no success handoff"));
    }
    if [&terminal, handoff]
        .iter()
        .any(|content| content["run_id"] != run || content["plan_scope"] != scope)
    {
        return Err(archive_error("success handoff scope or run mismatch"));
    }
    let selection =
        selection.ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    if selection["identity"] != json!({"kind":"run","id":run})
        || selection["source_worktree"] != terminal["source_worktree"]
    {
        return Err(archive_error("archive identity mismatch"));
    }
    let name = run_archive_file_name(&selection)?;
    let path = primary_checkout_root(root, common)?
        .join(".dev/reports/evidences")
        .join(&name);
    check_archive_path(&path)?;
    let bytes = fs::read(&path).map_err(|error| {
        archive_error(format!("archive unavailable: {}: {error}", path.display()))
    })?;
    check_run_archive_bytes(&bytes, &selection)?;
    // The source worktree still exists, so the whole handoff verifies against it.
    if terminal["source_worktree"] == json!(root)
        && read_archived_handoff(root, scope)?.is_none_or(|found| found.run_id != run)
    {
        return Err(archive_error(
            "success handoff does not answer for this run",
        ));
    }
    Ok(Some(json!({"name":name,"sha256":digest_bytes(&bytes),
        "handoff_sha256":digest_bytes(&archive_json(handoff)?),
        "source_worktree":terminal["source_worktree"]})))
}

/// The terminal ZIP identity that a boundary proof saved. A full proof saved none.
fn boundary_archive_identity(
    common: &Path,
    proof: &ArchiveProof,
) -> Result<Option<Value>, CaptureError> {
    if proof.schema_version != BOUNDARY_SCHEMA {
        return Ok(None);
    }
    let entry = boundary_entry(&proof.source_worktree, &proof.run_id, &proof.boundary)?;
    match EvidenceStore::open(common)?.read(&entry, BOUNDARY_ARCHIVE_EVENT) {
        Ok(record) => Ok(Some(record.content)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The retired run whose finalize gate runs at this worktree, through its verified handoff.
pub(crate) fn retired_finalize_run(repo: &Path, prompt: &Path) -> Result<Option<String>, String> {
    let scope = super::dispatch::resolve_scope(prompt)?;
    read_archived_handoff(repo, &scope)
        .map(|found| found.map(|handoff| handoff.run_id))
        .map_err(|error| error.to_string())
}

/// Admits finalize accounting for a retired run only through its verified success handoff.
fn admit_retired_finalize(
    common: &Path,
    input: &BeginInput,
    run: &str,
) -> Result<(), CaptureError> {
    let root = input.worktree.canonicalize()?;
    let common = common.canonicalize()?;
    let terminal = retired_record(&EvidenceStore::open(&common)?, run)?
        .ok_or_else(|| archive_error("this execution has no terminal record"))?;
    let scope = terminal.content["plan_scope"]
        .as_str()
        .ok_or_else(|| archive_error("malformed terminal record"))?;
    if input
        .plan_scope
        .as_deref()
        .is_some_and(|other| other != scope)
    {
        return Err(archive_error("success handoff scope or run mismatch"));
    }
    boundary_terminal_archive(&common, &root, run, scope).map(drop)
}

/// The evidence entry that keeps what one boundary preserves. It is never an archive source.
fn boundary_entry(root: &Path, run: &str, boundary: &str) -> Result<String, CaptureError> {
    let digest = digest_bytes(&archive_json(&json!([root, run, boundary]))?);
    Ok(format!("boundary-{}", &digest[..24]))
}

fn boundary_body_id(source: &ArchivedSource) -> Result<String, CaptureError> {
    let identity = json!([source.class.label(), source.path, source.original_sha256]);
    Ok(format!(
        "body-{}",
        &digest_bytes(&archive_json(&identity)?)[..32]
    ))
}

/// Saves one boundary record once. An existing record must hold the same content.
fn publish_boundary_record(
    common: &Path,
    entry: &str,
    id: &str,
    kind: &str,
    content: Value,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    match store.read(entry, id) {
        Ok(existing) if existing.content == content => Ok(()),
        Ok(_) => Err(archive_error("a different boundary record already exists")),
        Err(StoreError::NotFound(_)) => {
            let operation = format!("op-{}", &digest_bytes(entry.as_bytes())[..16]);
            store.publish(&event(entry, &operation, id, "closeout", kind, content))?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Whether removing the worktree or its runtime records would lose the file at `path`.
fn vanishing_source(common: &Path, root: &Path, path: &Path) -> bool {
    let path = comparable_path(path);
    path.starts_with(comparable_path(root)) && !path.starts_with(comparable_path(common))
}

/// Digests of the bytes that the terminal ZIP of a run holds.
fn terminal_zip_digests(common: &Path, run: &str) -> Result<BTreeSet<String>, CaptureError> {
    let selection = saved_selection(common, run)?
        .ok_or_else(|| archive_error("this execution has no saved archive selection"))?;
    Ok(selection["items"]
        .as_object()
        .ok_or_else(|| archive_error("archive selection lacks items"))?
        .values()
        .filter_map(|item| item["sha256"].as_str().map(str::to_owned))
        .collect())
}

/// Saves every vanishing body that the terminal ZIP does not hold, then drops the contents from
/// the items.
fn keep_later_bodies(
    common: &Path,
    root: &Path,
    run: &str,
    boundary: &str,
    sources: Vec<ArchivedSource>,
) -> Result<Vec<ArchivedSource>, CaptureError> {
    let zipped = terminal_zip_digests(common, run)?;
    let entry = boundary_entry(root, run, boundary)?;
    sources
        .into_iter()
        .map(|mut source| {
            if source.class == SourceClass::Link {
                return Ok(source);
            }
            let content = source.content.take();
            let later = source
                .archived_sha256
                .as_ref()
                .is_some_and(|digest| !zipped.contains(digest));
            if let Some(content) = content.filter(|_| later) {
                if vanishing_source(common, root, &source.path) {
                    publish_boundary_record(
                        common,
                        &entry,
                        &boundary_body_id(&source)?,
                        "boundary-body",
                        json!({"run_id":run,"boundary":boundary,"path":source.path,
                            "original_sha256":source.original_sha256,
                            "original_length":source.original_length,
                            "archived_sha256":source.archived_sha256,"content":content}),
                    )?;
                }
            }
            Ok(source)
        })
        .collect()
}

/// Before a deletion, every vanishing item of a boundary proof and of its prior proof must be in
/// the terminal ZIP or in a saved body of the same run, path and digest.
fn verify_later_bodies(
    common: &Path,
    proof: &ArchiveProof,
    prior: Option<&ArchiveProof>,
) -> Result<(), CaptureError> {
    if proof.schema_version != BOUNDARY_SCHEMA {
        return Ok(());
    }
    let zipped = terminal_zip_digests(common, &proof.run_id)?;
    let store = EvidenceStore::open(common)?;
    for owner in std::iter::once(proof).chain(prior) {
        let entry = boundary_entry(&owner.source_worktree, &owner.run_id, &owner.boundary)?;
        for source in &owner.archive_set {
            let Some(digest) = source.archived_sha256.as_deref() else {
                continue;
            };
            if source.class == SourceClass::Link
                || zipped.contains(digest)
                || !vanishing_source(common, &owner.source_worktree, &source.path)
            {
                continue;
            }
            let saved = store
                .read(&entry, &boundary_body_id(source)?)
                .map_err(|error| {
                    archive_error(format!(
                        "saved body unavailable: {}: {error}",
                        source.path.display()
                    ))
                })?;
            if saved.content_hash != digest_bytes(&archive_json(&saved.content)?)
                || saved.content["run_id"] != proof.run_id.as_str()
                || saved.content["path"] != json!(source.path)
                || saved.content["content"]
                    .as_str()
                    .is_none_or(|content| digest_bytes(content.as_bytes()) != digest)
            {
                return Err(archive_error(format!(
                    "saved body differs: {}",
                    source.path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Refuses cleanup without an archive proof when the common store shows that this scope was
/// archived, or when that cannot be read.
pub(crate) fn refuse_proofless_cleanup(common: &Path, scope: &str) -> Result<(), CaptureError> {
    let archive = archive_root(&common.canonicalize()?);
    for (directory, proofs) in [("proofs", true), ("closures", false)] {
        let directory = archive.join(directory);
        check_archive_path(&directory)?;
        let files = match fs::read_dir(directory) {
            Ok(files) => files,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for file in files {
            let path = file?.path();
            check_archive_path(&path)?;
            let (found, boundary) = if proofs {
                let id = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .ok_or_else(|| archive_error("unreadable archive store"))?;
                let proof = read_archive_proof(common, id)?;
                (proof.scope, Some(proof.boundary))
            } else {
                let value: Value = serde_json::from_slice(&fs::read(&path)?)
                    .map_err(|error| archive_error(error.to_string()))?;
                let found = value["scope"]
                    .as_str()
                    .ok_or_else(|| archive_error("unreadable archive store"))?;
                (found.to_owned(), None)
            };
            if found == scope && boundary.is_none_or(|boundary| boundary == "worktree-remove") {
                return Err(archive_error(
                    "this scope has an archive, so cleanup requires an archive proof",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn archive_sources(request: &ArchiveRequest) -> Result<Value, CaptureError> {
    let (common, root) = archive_context(request)?;
    let target = root.join(
        request
            .target
            .as_ref()
            .ok_or_else(|| archive_error("missing archive target"))?,
    );
    check_archive_path(&target)?;
    let target = target.canonicalize()?;
    if target.parent() != Some(root.join(".dev/plans").as_path()) {
        return Err(archive_error("archive target must be a plan or prompt"));
    }
    let scope = super::dispatch::resolve_scope(&target).map_err(archive_error)?;
    if target.file_name().is_none_or(|name| {
        name != format!("{scope}.md").as_str() && name != format!("{scope}.prompt.md").as_str()
    }) {
        return Err(archive_error(
            "archive target filename does not match its scope",
        ));
    }
    let _lock = archive_operation_lock(&common)?;
    if request.prior_proof.is_some() && request.boundary != "pipeline-clean" {
        return Err(archive_error("prior proof boundary mismatch"));
    }
    let prior = closeout_prior_proof(
        &common,
        &root,
        &request.run,
        &scope,
        request.prior_proof.as_deref(),
    )?;
    let terminal = boundary_terminal_archive(&common, &root, &request.run, &scope)?;
    let selected = archive_evidence_entries(&common, &root, &request.run, &scope)?;
    archive_writers_stopped(&common, &selected, &root, &scope)?;
    drop(archive_writer_lock(
        &common.join("gal/usage/v1").join(&request.run),
    )?);
    let mut markers = BTreeSet::new();
    // Finalize still accounts to a retired run between its boundaries, so only a run of a known
    // old generation closes its evidence and usage here.
    if terminal.is_none() {
        for entry in &selected {
            markers.insert(close_evidence_entry(&common, entry)?);
        }
        pipeline::usage::UsageStore::open(&common)?.close_run(&request.run)?;
        markers.insert(
            common
                .join("gal/usage/v1")
                .join(&request.run)
                .join(".closed"),
        );
    }
    let schema = if terminal.is_some() {
        BOUNDARY_SCHEMA
    } else {
        ARCHIVE_SCHEMA
    };
    let closure = archive_root(&common).join("closures").join(format!(
        "{}.json",
        digest_bytes(&archive_json(&json!([root, request.run, scope]))?)
    ));
    let boundary = closure_boundary_to_record(&common, &closure, &request.boundary)?;
    archive_replace(
        &closure,
        &archive_json(
            &json!({"source_worktree":root,"run_id":request.run,"scope":scope,"boundary":boundary,"generation":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string()}),
        )?,
    )?;
    markers.insert(closure);
    let closure_markers = markers
        .into_iter()
        .map(|path| Ok((path.clone(), digest_bytes(&fs::read(path)?))))
        .collect::<Result<BTreeMap<_, _>, CaptureError>>()?;
    let collected = archive_source_files(
        &common,
        &root,
        &request.run,
        &scope,
        &selected,
        ARCHIVE_SCHEMA,
        prior.as_ref(),
    )?;
    let mut sources = read_archive_sources(&collected)?;
    let source_set_id = source_set_digest(schema, &sources)?;
    if let Some(terminal) = terminal {
        publish_boundary_record(
            &common,
            &boundary_entry(&root, &request.run, &request.boundary)?,
            BOUNDARY_ARCHIVE_EVENT,
            BOUNDARY_ARCHIVE_EVENT,
            terminal,
        )?;
        sources = keep_later_bodies(&common, &root, &request.run, &request.boundary, sources)?;
    }
    let files = collected.files;
    let to_delete_set = files
        .iter()
        .filter(|path| match request.boundary.as_str() {
            "worktree-remove" => path.starts_with(&root) && !path.starts_with(&common),
            _ => {
                path.starts_with(root.join(".dev/pipeline").join(&scope))
                    || **path == root.join(".dev/plans").join(format!("{scope}.md"))
                    || **path == root.join(".dev/plans").join(format!("{scope}.prompt.md"))
            }
        })
        .cloned()
        .collect();
    let terminal_operation_id = format!(
        "archive-{}",
        &digest_bytes(&archive_json(&json!([
            source_set_id,
            request.boundary,
            now()
        ]))?)[..24]
    );
    let git_version = std::process::Command::new("git")
        .arg("--version")
        .output()?;
    if !git_version.status.success() {
        return Err(archive_error("Git version unavailable"));
    }
    let proof = ArchiveProof { schema_version: schema, run_id: request.run.clone(), source_worktree: root.clone(), boundary: request.boundary.clone(), plan: target, scope, source_set_id: source_set_id.clone(), terminal_operation_id, prior_proof: request.prior_proof.clone(), redaction_rule_version: "archive-redaction-v1".into(), redaction_scope: "all source contents; credentials, authorization headers, known secret environment values; original SHA-256 retained".into(), closure_markers, archive_set: sources, to_delete_set, collector_versions: json!({"gal":env!("CARGO_PKG_VERSION"),"git":String::from_utf8_lossy(&git_version.stdout).trim()}) };
    let bytes = archive_json(&proof.to_value())?;
    let id = digest_bytes(&bytes);
    let path = archive_root(&common)
        .join("proofs")
        .join(format!("{id}.json"));
    archive_write(&path, &bytes)?;
    read_archive_proof(&common, &id)?;
    let reread = read_archive_sources(&archive_source_files(
        &common,
        &root,
        &request.run,
        &proof.scope,
        &selected,
        ARCHIVE_SCHEMA,
        prior.as_ref(),
    )?)?;
    if source_set_digest(schema, &reread)? != source_set_id {
        return Err(archive_error("source changed during archive"));
    }
    archive_write(
        &archive_root(&common)
            .join("closeout")
            .join(format!("{id}.json")),
        &archive_json(
            &json!({"archive_proof_id":id,"source_set_id":source_set_id,"run_id":request.run,"source_worktree":root,"boundary":request.boundary,"terminal_operation_id":proof.terminal_operation_id,"status":"awaiting-verification"}),
        )?,
    )?;
    Ok(json!({"archive_proof_id":id,"source_set_id":source_set_id}))
}

pub(crate) fn verify_archive(request: &ArchiveRequest) -> Result<Value, CaptureError> {
    let (common, root) = archive_context(request)?;
    let _lock = archive_operation_lock(&common)?;
    let id = request
        .proof
        .as_deref()
        .ok_or_else(|| archive_error("missing archive proof"))?;
    let proof = read_archive_proof(&common, id)?;
    if proof.run_id != request.run
        || proof.source_worktree != root
        || proof.boundary != request.boundary
        || request.source_set.as_deref() != Some(&proof.source_set_id)
    {
        return Err(archive_error(
            "archive run, worktree, boundary, or source set mismatch",
        ));
    }
    let revoked = archive_root(&common)
        .join("revoked")
        .join(format!("{id}.json"));
    check_archive_path(&revoked)?;
    if revoked.exists() {
        return Err(archive_error(
            "archive proof revoked; re-archive before deletion",
        ));
    }
    let closeout_path = archive_root(&common)
        .join("closeout")
        .join(format!("{id}.json"));
    check_archive_path(&closeout_path)?;
    let closeout: Value = serde_json::from_slice(&fs::read(closeout_path)?)
        .map_err(|error| archive_error(error.to_string()))?;
    if closeout["archive_proof_id"] != id || closeout["source_set_id"] != proof.source_set_id {
        return Err(archive_error("archive closeout record mismatch"));
    }
    let validation = (|| -> Result<(), CaptureError> {
        for (path, digest) in &proof.closure_markers {
            check_archive_path(path)?;
            if digest_bytes(&fs::read(path)?) != *digest {
                return Err(archive_error("source reopened: archive closure revoked"));
            }
        }
        let prior = closeout_prior_proof(
            &common,
            &root,
            &request.run,
            &proof.scope,
            proof.prior_proof.as_deref(),
        )?;
        let selected = archive_evidence_entries(&common, &root, &request.run, &proof.scope)?;
        let mut writer_locks = Vec::new();
        writer_locks.push(archive_writer_lock(
            &common.join("gal/usage/v1").join(&request.run),
        )?);
        for entry in &selected {
            writer_locks.push(archive_writer_lock(
                &common.join("gal/evidence/v1").join(entry),
            )?);
        }
        archive_writers_stopped(&common, &selected, &root, &proof.scope)?;
        let current = read_archive_sources(&archive_source_files(
            &common,
            &root,
            &request.run,
            &proof.scope,
            &selected,
            proof.schema_version,
            prior.as_ref(),
        )?)?;
        if original_identities(&current) != original_identities(&proof.archive_set) {
            return Err(archive_error("archive source set or digest changed"));
        }
        verify_later_bodies(&common, &proof, prior.as_ref())
    })();
    if let Err(error) = validation {
        archive_write(
            &revoked,
            &archive_json(
                &json!({"archive_proof_id":id,"reason":archive_redact(&error.to_string())}),
            )?,
        )?;
        return Err(error);
    }
    let output = verified_record(id, &proof);
    let path = archive_root(&common)
        .join("verified")
        .join(format!("{id}.json"));
    if !path.exists() {
        archive_write(&path, &archive_json(&output)?)?;
    }
    if proof.schema_version == BOUNDARY_SCHEMA {
        publish_boundary_record(
            &common,
            &boundary_entry(&root, &proof.run_id, &proof.boundary)?,
            &format!("verified-{}", &id[..24]),
            "boundary-verified",
            output.clone(),
        )?;
    }
    Ok(output)
}
pub(crate) struct CleanupOutcome {
    pub operation_id: Option<String>,
    pub result: Result<&'static str, CaptureError>,
}

fn cleanup_git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn cleanup_revision(root: &Path, revision: &str) -> Option<String> {
    let bytes = cleanup_git(
        root,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    let value = std::str::from_utf8(&bytes).ok()?.trim();
    (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_owned())
}

fn cleanup_state_change_is_safe(
    root: &Path,
    before: &str,
    after: &str,
    scope: &str,
    base: &str,
) -> Option<()> {
    use super::state_merge::{
        enforce_recent_closeouts_invariants, parse_keyed_table, split_sections, SectionKind,
    };
    if before == after {
        return Some(());
    }
    let before = split_sections(before).ok()?;
    let after = split_sections(after).ok()?;
    if before.len() != after.len() {
        return None;
    }
    for (before, after) in before.iter().zip(&after) {
        if before.kind != after.kind || before.heading != after.heading {
            return None;
        }
        if before.body == after.body {
            continue;
        }
        if !matches!(
            before.kind,
            SectionKind::ActivePlans | SectionKind::RecentCloseouts
        ) {
            return None;
        }
        let original = parse_keyed_table(before.kind, &before.body).ok()?;
        let current = parse_keyed_table(after.kind, &after.body).ok()?;
        if original.prefix != current.prefix || original.suffix != current.suffix {
            return None;
        }
        let mut rows = original.rows.clone();
        if before.kind == SectionKind::ActivePlans {
            rows.retain(|row| {
                ![
                    format!("`.dev/plans/{scope}.md`"),
                    format!("`.dev/plans/{scope}.prompt.md`"),
                ]
                .contains(&row.key)
            });
            if original.rows.len().checked_sub(rows.len()) != Some(1) {
                return None;
            }
        } else {
            let added = current.rows.first()?;
            let name = added.cells[1].trim_matches('`');
            if !(name == scope || name.ends_with(&format!("({scope})")))
                || added.cells[3] != "ABSORBED"
            {
                return None;
            }
            let landing = added.cells[2].trim_matches('`');
            if cleanup_revision(root, landing).as_deref() != Some(landing)
                || cleanup_git(root, &["merge-base", "--is-ancestor", landing, base]).is_none()
            {
                return None;
            }
            rows.retain(|row| row.key != added.key);
            rows.insert(0, added.clone());
            rows = enforce_recent_closeouts_invariants(rows, 0).ok()?;
        }
        let rendered = format!(
            "{}{}{}",
            original.prefix,
            rows.iter()
                .map(|row| format!("| {} |\n", row.cells.join(" | ")))
                .collect::<String>(),
            original.suffix
        );
        if rendered != after.body {
            return None;
        }
    }
    Some(())
}

fn reconstruct_cleanup_range(
    root: &Path,
    proof: &ArchiveProof,
    base: &str,
    end: &str,
) -> Option<Value> {
    if cleanup_revision(root, base).as_deref() != Some(base)
        || cleanup_revision(root, end).as_deref() != Some(end)
    {
        return None;
    }
    let parents = cleanup_git(root, &["rev-list", "--parents", "-n", "1", end])?;
    let parents = std::str::from_utf8(&parents)
        .ok()?
        .split_whitespace()
        .collect::<Vec<_>>();
    if parents != [end, base] {
        return None;
    }
    let paths = [
        format!(".dev/plans/{}.md", proof.scope),
        format!(".dev/plans/{}.prompt.md", proof.scope),
    ];
    let raw = cleanup_git(
        root,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "-M",
            "-C",
            base,
            end,
            "--",
        ],
    )?;
    if !super::documentation_verification::raw_diff_is_safe(&raw, |path| {
        paths.iter().any(|plan| plan == path) || path == ".dev/state.md"
    }) {
        return None;
    }
    for path in &paths {
        let archived = proof.archive_set.iter().find(|source| {
            source.class == SourceClass::Live && source.path == proof.source_worktree.join(path)
        })?;
        let bytes = cleanup_git(root, &["show", &format!("{base}:{path}")])?;
        if archived.original_sha256.as_deref() != Some(&digest_bytes(&bytes))
            || archived.original_length != bytes.len()
            || !cleanup_git(root, &["ls-tree", "-z", end, "--", path])?.is_empty()
        {
            return None;
        }
    }
    let before = cleanup_git(root, &["show", &format!("{base}:.dev/state.md")]);
    let after = cleanup_git(root, &["show", &format!("{end}:.dev/state.md")]);
    let state_sha256 = match (before, after) {
        (None, None) => Value::Null,
        (Some(before), Some(after)) => {
            let before_text = std::str::from_utf8(&before).ok()?;
            let after_text = std::str::from_utf8(&after).ok()?;
            cleanup_state_change_is_safe(root, before_text, after_text, &proof.scope, base)?;
            json!({"before":digest_bytes(&before),"after":digest_bytes(&after)})
        }
        _ => return None,
    };
    Some(
        json!({"archive_source_set_id":proof.source_set_id,"plan_scope":proof.scope,
        "plan_paths":paths,"base":base,"head":end,"state_sha256":state_sha256}),
    )
}

fn cleanup_range_binding(root: &Path, proof: &ArchiveProof) -> Option<Value> {
    if cleanup_git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])? != b"main\n" {
        return None;
    }
    let end = cleanup_revision(root, "HEAD")?;
    let base = cleanup_revision(root, "HEAD^")?;
    reconstruct_cleanup_range(root, proof, &base, &end)
}

pub(crate) fn verified_cleanup_diff(root: &Path, base: &str, end: &str) -> bool {
    let verify = || -> Option<()> {
        let common = super::usage::git_common_dir_in(root).ok()?;
        let directory = archive_root(&common).join("closeout");
        check_archive_path(&directory).ok()?;
        for entry in fs::read_dir(directory).ok()? {
            let path = entry.ok()?.path();
            check_archive_path(&path).ok()?;
            let value: Value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            let binding = &value["verification_close_range"];
            if value["status"] != "completed"
                || value["cleanup_result"] != "removed"
                || binding["base"] != base
                || binding["head"] != end
            {
                continue;
            }
            let id = value["archive_proof_id"].as_str()?;
            let proof = read_archive_proof(&common, id).ok()?;
            if value["source_set_id"] != proof.source_set_id
                || value["run_id"] != proof.run_id
                || proof.boundary != "pipeline-clean"
                || archive_root(&common)
                    .join("revoked")
                    .join(format!("{id}.json"))
                    .exists()
                || reconstruct_cleanup_range(root, &proof, base, end).as_ref() != Some(binding)
            {
                continue;
            }
            let operation = value["terminal_operation_id"].as_str()?;
            let terminal_path = archive_root(&common)
                .join("operations")
                .join(format!("{operation}.json"));
            check_archive_path(&terminal_path).ok()?;
            let terminal: Value = serde_json::from_slice(&fs::read(terminal_path).ok()?).ok()?;
            if terminal["source_kind"] == "operation-end"
                && terminal["status"] == "completed"
                && terminal["archive_proof_id"] == id
                && terminal["verification_close_range"] == *binding
            {
                return Some(());
            }
        }
        None
    };
    verify().is_some()
}

fn validate_cleanup_archive(
    common: &Path,
    root: &Path,
    scope: &str,
    run: &str,
    id: &str,
    proof: &ArchiveProof,
) -> Result<Vec<Option<fs::File>>, CaptureError> {
    if proof.run_id != run
        || proof.source_worktree != root
        || proof.scope != scope
        || proof.boundary != "pipeline-clean"
    {
        return Err(archive_error(
            "main archive run, worktree, scope, or boundary mismatch",
        ));
    }
    let revoked = archive_root(common)
        .join("revoked")
        .join(format!("{id}.json"));
    check_archive_path(&revoked)?;
    if revoked.exists() {
        return Err(archive_error(
            "archive proof revoked; re-archive before deletion",
        ));
    }
    let verified = archive_root(common)
        .join("verified")
        .join(format!("{id}.json"));
    check_archive_path(&verified)?;
    let verified: Value = serde_json::from_slice(&fs::read(verified)?)
        .map_err(|error| archive_error(error.to_string()))?;
    if verified != verified_record(id, proof) {
        return Err(archive_error("main archive has no matching verification"));
    }
    for (path, digest) in &proof.closure_markers {
        check_archive_path(path)?;
        if digest_bytes(&fs::read(path)?) != *digest {
            return Err(archive_error("source reopened: archive closure revoked"));
        }
    }
    let prior = closeout_prior_proof(common, root, run, scope, proof.prior_proof.as_deref())?;
    verify_later_bodies(common, proof, prior.as_ref())?;
    let selected = archive_evidence_entries(common, root, run, scope)?;
    let mut writer_locks = vec![archive_writer_lock(&common.join("gal/usage/v1").join(run))?];
    for entry in &selected {
        writer_locks.push(archive_writer_lock(
            &common.join("gal/evidence/v1").join(entry),
        )?);
    }
    archive_writers_stopped(common, &selected, root, scope)?;
    let plans = BTreeSet::from([
        root.join(".dev/plans").join(format!("{scope}.md")),
        root.join(".dev/plans").join(format!("{scope}.prompt.md")),
    ]);
    let runtime = root.join(".dev/pipeline").join(scope);
    let expected: BTreeSet<_> = proof
        .archive_set
        .iter()
        .map(|source| source.path.clone())
        .collect();
    let mut current = archive_primary_files(common, root, run, scope, &selected)?;
    current.extend(expected.iter().cloned());
    if current != expected {
        return Err(archive_error("unarchived files in cleanup source set"));
    }
    if !plans.contains(&proof.plan)
        || !proof.archive_set.iter().any(|source| {
            source.class == SourceClass::Live
                && source.path == proof.plan
                && holds_source(proof, source)
        })
        || proof.to_delete_set
            != expected
                .iter()
                .filter(|path| path.starts_with(&runtime) || plans.contains(*path))
                .cloned()
                .collect()
    {
        return Err(archive_error(
            "deleted plan or cleanup set is not fully archived",
        ));
    }
    // Earlier versions are proven by the records that name them, which are live items here.
    for source in proof
        .archive_set
        .iter()
        .filter(|source| source.class != SourceClass::Historical)
    {
        if source.class == SourceClass::Link {
            // The node is compared by its descriptor. Its target is never read.
            if let Some(parent) = source.path.parent() {
                check_archive_path(parent)?;
            }
            let node = read_link_node(&source.path)?;
            if source.original_sha256.as_deref() != Some(&node.original_digest())
                || source.original_length != node.target_bytes().len()
            {
                return Err(archive_error("archive source set or digest changed"));
            }
            continue;
        }
        // A path of the removed source worktree is proven by the validated prior proof.
        if let Some(prior) = prior
            .as_ref()
            .filter(|prior| removed_source_path(prior, &source.path))
        {
            if !prior.archive_set.iter().any(|earlier| earlier == source) {
                return Err(archive_error("archive source differs from the prior proof"));
            }
            continue;
        }
        check_archive_path(&source.path)?;
        let bytes = match fs::read(&source.path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if bytes.is_none() && plans.contains(&source.path) {
            continue;
        }
        if bytes.as_ref().map(|bytes| digest_bytes(bytes)) != source.original_sha256
            || bytes.as_ref().map_or(0, Vec::len) != source.original_length
        {
            return Err(archive_error("archive source set or digest changed"));
        }
    }
    Ok(writer_locks)
}

pub(crate) fn consume_cleanup_archive<F>(
    common: &Path,
    root: &Path,
    scope: &str,
    run: &str,
    id: &str,
    cleanup: F,
) -> CleanupOutcome
where
    F: FnOnce() -> Result<&'static str, String>,
{
    let mut operation_id = None;
    let result = (|| -> Result<&'static str, CaptureError> {
        let common = common.canonicalize()?;
        let root = root.canonicalize()?;
        let operation = format!(
            "cleanup-{}",
            &digest_bytes(&archive_json(&json!([
                root,
                scope,
                run,
                id,
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
                    .to_string()
            ]))?)[..24]
        );
        let path = archive_root(&common)
            .join("operations")
            .join(format!("{operation}.json"));
        let mut record = json!({"schema_version":1,"operation_id":operation,
            "terminal_operation_id":operation,"source_kind":"operation-begin","phase":"closeout",
            "archive_proof_id":id,"run_id":run,"source_worktree":root,"scope":scope,
            "boundary":"pipeline-clean","status":"started"});
        archive_write(&path, &archive_json(&record)?)?;
        operation_id = Some(operation.clone());
        let result = (|| -> Result<&'static str, CaptureError> {
            let _lock = archive_operation_lock(&common)?;
            let mut closeout = None;
            let result = (|| -> Result<&'static str, CaptureError> {
                let proof = read_archive_proof(&common, id)?;
                if proof.run_id == run
                    && proof.source_worktree == root
                    && proof.scope == scope
                    && proof.boundary == "pipeline-clean"
                {
                    let closeout_path = archive_root(&common)
                        .join("closeout")
                        .join(format!("{id}.json"));
                    check_archive_path(&closeout_path)?;
                    let mut value: Value = serde_json::from_slice(&fs::read(&closeout_path)?)
                        .map_err(|error| archive_error(error.to_string()))?;
                    if value["archive_proof_id"] != id
                        || value["source_set_id"] != proof.source_set_id
                    {
                        return Err(archive_error("archive closeout record mismatch"));
                    }
                    value["terminal_operation_id"] = json!(operation);
                    value["status"] = json!("cleanup-started");
                    archive_replace(&closeout_path, &archive_json(&value)?)?;
                    closeout = Some((closeout_path, value));
                }
                let _writer_locks = match validate_cleanup_archive(
                    &common, &root, scope, run, id, &proof,
                ) {
                    Ok(locks) => locks,
                    Err(error) => {
                        if closeout.is_some() {
                            let revoked = archive_root(&common)
                                .join("revoked")
                                .join(format!("{id}.json"));
                            check_archive_path(&revoked)?;
                            if !revoked.exists() {
                                archive_write(
                                    &revoked,
                                    &archive_json(
                                        &json!({"archive_proof_id":id,"reason":archive_redact(&error.to_string())}),
                                    )?,
                                )?;
                            }
                        }
                        return Err(error);
                    }
                };
                if let Some(binding) = cleanup_range_binding(&root, &proof) {
                    record["verification_close_range"] = binding.clone();
                    if let Some((_, value)) = closeout.as_mut() {
                        value["verification_close_range"] = binding;
                    }
                }
                if proof.schema_version == BOUNDARY_SCHEMA {
                    // The cleanup operation is saved before the first deletion.
                    publish_boundary_record(
                        &common,
                        &boundary_entry(&root, run, &proof.boundary)?,
                        &operation,
                        "boundary-cleanup",
                        record.clone(),
                    )?;
                }
                cleanup().map_err(archive_error)
            })();
            record["source_kind"] = json!("operation-end");
            record["status"] = json!(if result.is_ok() {
                "completed"
            } else {
                "refused"
            });
            record["cleanup_result"] = json!(match &result {
                Ok(value) => *value,
                Err(_) => "refused",
            });
            record["reason"] = result
                .as_ref()
                .err()
                .map(|error| json!(archive_redact(&error.to_string())))
                .unwrap_or(Value::Null);
            archive_replace(&path, &archive_json(&record)?)?;
            if let Some((path, mut value)) = closeout.take() {
                value["terminal_operation_id"] = json!(operation);
                value["status"] = record["status"].clone();
                value["cleanup_result"] = record["cleanup_result"].clone();
                value["reason"] = record["reason"].clone();
                archive_replace(&path, &archive_json(&value)?)?;
            }
            result
        })();
        if let Some(error) = result
            .as_ref()
            .err()
            .filter(|_| record["status"] == "started")
        {
            record["source_kind"] = json!("operation-end");
            record["status"] = json!("refused");
            record["cleanup_result"] = json!("refused");
            record["reason"] = json!(archive_redact(&error.to_string()));
            archive_replace(&path, &archive_json(&record)?)?;
        }
        result
    })();
    CleanupOutcome {
        operation_id,
        result,
    }
}

pub(crate) fn end(
    common_dir: &Path,
    operation_id: &str,
    status: &str,
    plan: Option<&Path>,
    reason: Option<&str>,
) -> Result<(), CaptureError> {
    if !matches!(status, "completed" | "stopped")
        || (status == "completed" && reason.is_some())
        || (status == "stopped" && !reason.is_some_and(super::usage::is_stop_reason))
    {
        return Err(CaptureError("invalid status or reason".into()));
    }
    let entry = entry_id(operation_id)?;
    let store = EvidenceStore::open(common_dir)?;
    let _lock = lock(common_dir)?;
    let begin = store.read(&entry, operation_id)?;
    let (plan_path, plan_digest) = match plan {
        Some(path) => (
            Some(path.to_string_lossy().into_owned()),
            Some(digest_bytes(&fs::read(path)?)),
        ),
        None => (None, None),
    };
    let content =
        json!({"status":status,"reason":reason,"plan":plan_path,"plan_sha256":plan_digest});
    let id = format!("{operation_id}-end");
    match store.read(&entry, &id) {
        Ok(existing) if existing.content == content => return Ok(()),
        Ok(_) => {
            return Err(CaptureError(
                "operation already ended with different content".into(),
            ));
        }
        Err(StoreError::NotFound(_)) => {}
        Err(e) => return Err(e.into()),
    }
    store.publish(&event(
        &entry,
        operation_id,
        &id,
        &begin.phase,
        "operation-end",
        content,
    ))?;
    Ok(())
}

/// Runs one gate for a target closed by a main archive and for an open one, with a receipt path
/// that names neither, and reports for which target the gate result was captured.
#[cfg(test)]
pub(crate) fn probe_gate_scope(closed: &str, mut run: impl FnMut(&str, &str)) -> [bool; 2] {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(temp.path())
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let closures = archive_root(&root.join(".git")).join("closures");
    fs::create_dir_all(&closures).unwrap();
    fs::write(
        closures.join("closed.json"),
        json!({"source_worktree":root,"scope":closed,"boundary":"pipeline-clean"}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    for scope in ["closed", "open"] {
        for name in [format!("{scope}.md"), format!("{scope}.prompt.md")] {
            fs::write(root.join(".dev/plans").join(name), "# Plan\n").unwrap();
        }
    }
    // A gate that judges changes needs a committed baseline.
    for args in [
        &["add", "."][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root).unwrap();
    for scope in ["closed", "open"] {
        run(
            scope,
            &format!(".dev/pipeline/elsewhere/{scope}.receipt.md"),
        );
    }
    std::env::set_current_dir(original).unwrap();
    let store = EvidenceStore::open(&root.join(".git")).unwrap();
    let mut captured = [false, false];
    for directory in fs::read_dir(root.join(".git/gal/evidence/v1"))
        .into_iter()
        .flatten()
    {
        let entry = directory.unwrap().file_name().into_string().unwrap();
        if !entry.starts_with("entry-") {
            continue;
        }
        for record in entries(&store, &entry).unwrap() {
            if record.source_kind != "gate-result" {
                continue;
            }
            let receipt = record.content["receipt_path"].as_str().unwrap();
            for (index, scope) in ["closed", "open"].into_iter().enumerate() {
                captured[index] |= receipt.ends_with(&format!("{scope}.receipt.md"));
            }
        }
    }
    captured
}
#[cfg(test)]
mod tests {
    #[test]
    fn captured_process_output_is_a_log_under_the_stages_or_units_of_a_test_run() {
        use std::path::Path;
        for path in [
            ".dev/pipeline/p/test-runs/run-1/stages/00-00-metadata/stdout.log",
            ".dev/pipeline/p/test-runs/run-1/stages/00-00-metadata/stderr.log",
            ".dev/pipeline/test-runs/run-1/units/unit-001/stdout.log",
        ] {
            assert!(super::captured_process_output(Path::new(path)), "{path}");
        }
        for path in [
            ".dev/pipeline/p/test-runs/run-1/run.json",
            ".dev/pipeline/p/test-runs/run-1/stages/00-00-metadata/stage.json",
            ".dev/pipeline/p/stages/00-00-metadata/stdout.log",
            ".dev/pipeline/p/units/unit-001/stderr.log",
            ".dev/pipeline/p/stdout.log",
        ] {
            assert!(!super::captured_process_output(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn report_boundary_collector_covers_only_absent_archived_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let removed_file = root.join("removed.log");
        let present = root.join("present.log");
        fs::write(&present, "present").unwrap();
        let digest = digest_bytes(b"archived");
        let members = [&removed_file, &present].map(|path| {
            let source = ArchivedSource {
                class: SourceClass::Live,
                path: path.to_path_buf(),
                original_sha256: Some(digest.clone()),
                original_length: 8,
                content: None,
                archived_sha256: Some(digest.clone()),
            };
            (
                (path.to_path_buf(), ARCHIVED_CANDIDATE, Some(digest.clone())),
                source,
            )
        });
        let mut sources = RemovedSources {
            prior: None,
            referenced: members.into_iter().collect(),
            origin: None,
        };
        let named = |sources: &RemovedSources<'_>| {
            sources
                .referenced
                .iter()
                .filter(|((_, label, _), _)| *label != ARCHIVED_CANDIDATE)
                .map(|(_, source)| source.clone())
                .collect::<Vec<_>>()
        };
        let other = digest_bytes(b"other");
        // A present file, a different digest and an unlisted path keep the existing rules.
        assert!(!sources.refer(&present, None).unwrap());
        assert!(!sources.refer(&removed_file, Some(&other)).unwrap());
        assert!(!sources.refer(&root.join("unlisted.log"), None).unwrap());
        assert!(named(&sources).is_empty());
        assert!(sources.refer(&removed_file, Some(&digest)).unwrap());
        assert!(sources.refer(&removed_file, None).unwrap());
        let kept = named(&sources);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].content.is_none());
    }

    #[test]
    fn prior_proof_validation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let common = root.join(".git");
        let archive = archive_root(&common);
        for directory in ["proofs", "verified", "revoked", "closures"] {
            fs::create_dir_all(archive.join(directory)).unwrap();
        }
        let source = root.join("removed-worktree");
        let held = source.join("held.md");
        let marker = archive.join("closures/prior.json");
        fs::write(&marker, "closure").unwrap();
        let publish = |change: &dyn Fn(&mut ArchiveProof)| {
            let mut proof = ArchiveProof {
                schema_version: ARCHIVE_SCHEMA,
                run_id: "run".into(),
                source_worktree: source.clone(),
                boundary: "worktree-remove".into(),
                plan: source.join("plan.md"),
                scope: "plan".into(),
                source_set_id: String::new(),
                terminal_operation_id: "archive-operation".into(),
                prior_proof: None,
                redaction_rule_version: "archive-redaction-v1".into(),
                redaction_scope: "all".into(),
                closure_markers: BTreeMap::from([(marker.clone(), digest_bytes(b"closure"))]),
                archive_set: vec![archived_source(SourceClass::Live, &held, b"held\n").unwrap()],
                to_delete_set: BTreeSet::new(),
                collector_versions: json!({}),
            };
            change(&mut proof);
            proof.source_set_id = source_set_digest(ARCHIVE_SCHEMA, &proof.archive_set).unwrap();
            let bytes = archive_json(&proof.to_value()).unwrap();
            let id = digest_bytes(&bytes);
            fs::write(archive.join("proofs").join(format!("{id}.json")), bytes).unwrap();
            let verified = archive_json(&verified_record(&id, &proof)).unwrap();
            fs::write(
                archive.join("verified").join(format!("{id}.json")),
                verified,
            )
            .unwrap();
            id
        };
        let validate = |id: &str| validated_prior_proof(&common, &root, "run", "plan", id);
        let good = publish(&|_| {});
        assert!(validate(&good).is_ok());
        let wrong: [&dyn Fn(&mut ArchiveProof); 7] = [
            &|proof| proof.run_id = "other".into(),
            &|proof| proof.scope = "other".into(),
            &|proof| proof.boundary = "pipeline-clean".into(),
            &|proof| proof.source_worktree = root.clone(),
            &|proof| proof.closure_markers.clear(),
            &|proof| {
                proof.closure_markers =
                    BTreeMap::from([(root.join("outside"), digest_bytes(b"closure"))])
            },
            &|proof| {
                proof.closure_markers = BTreeMap::from([(marker.clone(), digest_bytes(b"earlier"))])
            },
        ];
        for (index, change) in wrong.into_iter().enumerate() {
            assert!(validate(&publish(change)).is_err(), "{index}");
        }
        let record = format!("{good}.json");
        let verified = archive.join("verified").join(&record);
        let saved = fs::read(&verified).unwrap();
        fs::write(&verified, "{}").unwrap();
        assert!(validate(&good).is_err());
        fs::remove_file(&verified).unwrap();
        assert!(validate(&good).is_err());
        fs::write(&verified, saved).unwrap();
        fs::write(archive.join("revoked").join(&record), "{}").unwrap();
        assert!(validate(&good).is_err());
        fs::remove_file(archive.join("revoked").join(&record)).unwrap();

        // Without a local association only a valid prior proof binds the run.
        let bind = |prior: Option<&str>| {
            closeout_prior_proof(&common, &root, "run", "plan", prior).map(|_| ())
        };
        assert!(bind(None).is_err());
        assert!(bind(Some(&good)).is_ok());
        let receipt = root.join(".dev/pipeline/plan/preflight.receipt.md");
        fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        fs::write(&receipt, "run_id: other\n").unwrap();
        assert!(bind(Some(&good)).is_err());

        // A removed path is taken only from the prior proof and only with a held digest.
        let prior = validate(&good).unwrap();
        let mut removed = RemovedSources {
            prior: Some(&prior),
            referenced: BTreeMap::new(),
            origin: None,
        };
        assert!(removed
            .refer(&held, Some(&digest_bytes(b"held\n")))
            .unwrap());
        assert!(removed.refer(&held, None).unwrap());
        assert_eq!(removed.referenced.len(), 1);
        assert!(removed.refer(&held, Some(&digest_bytes(b"other"))).is_err());
        assert!(removed.refer(&source.join("unknown.md"), None).is_err());
        assert!(!removed.refer(&root.join("held.md"), None).unwrap());
        // Relative paths of a record the prior proof holds belong to the removed worktree.
        removed.enter_record(&root.join("record.json"), b"held\n");
        assert_eq!(removed.locate(&root, "held.md"), root.join("held.md"));
        removed.enter_record(&held, b"held\n");
        assert_eq!(removed.locate(&root, "held.md"), held);
        assert_eq!(
            removed.locate(&root, root.join("held.md").to_str().unwrap()),
            root.join("held.md")
        );
        fs::create_dir_all(&source).unwrap();
        assert!(!removed.refer(&held, None).unwrap());

        fs::write(archive.join("proofs").join(&record), "{}").unwrap();
        assert!(validate(&good).is_err());
    }
    #[test]
    fn finalize_writer_requires_end() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let common = root.join(".git");
        let operation = begin(
            &common,
            BeginInput {
                phase: "finalize".into(),
                invocation_id: "finalize-run".into(),
                run_id: Some("finalize-run".into()),
                worktree: root.clone(),
                host: "claude".into(),
                host_session: None,
                owner_pid: None,
                plan_scope: None,
            },
        )
        .unwrap()
        .operation_id;
        let selected =
            archive_evidence_entries(&common, &root, "finalize-run", "finalize").unwrap();
        let stopped = || archive_writers_stopped(&common, &selected, &root, "finalize");
        assert!(stopped()
            .unwrap_err()
            .to_string()
            .contains(&format!("active writer: {operation}")));
        end(&common, &operation, "completed", None, None).unwrap();
        stopped().unwrap();
    }
    #[test]
    fn gate_scope_uses_resolved_target() {
        let mut written = Vec::new();
        let captured = probe_gate_scope("closed", |scope, receipt| {
            let result: Result<(), std::io::Error> = write_gate_receipt(
                "gate",
                "mode",
                Path::new(receipt),
                "body",
                Some(scope),
                || Ok(()),
            );
            written.push(result.is_ok());
        });
        assert_eq!(captured, [false, true]);
        assert_eq!(written, [true, true]);
    }
    #[test]
    fn capture_target_policy() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let common = root.join(".git");
        let closures = archive_root(&common).join("closures");
        fs::create_dir_all(&closures).unwrap();
        fs::write(
            closures.join("closed.json"),
            json!({"source_worktree":root,"scope":"closed","boundary":"pipeline-clean"})
                .to_string(),
        )
        .unwrap();
        let open = |scope: Option<&str>| {
            begin(
                &common,
                BeginInput {
                    phase: "gate".into(),
                    invocation_id: format!("{scope:?}"),
                    run_id: None,
                    worktree: root.clone(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: None,
                    plan_scope: scope.map(str::to_owned),
                },
            )
        };
        assert!(open(Some("closed")).is_err());
        assert!(open(Some("open")).is_ok());
        assert!(open(None).is_ok());

        let plans = root.join(".dev/plans");
        fs::create_dir_all(&plans).unwrap();
        for scope in ["closed", "open"] {
            fs::write(plans.join(format!("{scope}.prompt.md")), "# Plan\n").unwrap();
        }
        for (scope, observed) in [("closed", false), ("open", true), ("missing", false)] {
            let prompt = PathBuf::from(format!(".dev/plans/{scope}.prompt.md"));
            let observation = PipelineObservation::start(&root, &prompt, json!({}));
            assert_eq!(
                root.join(".dev/pipeline").join(scope).exists(),
                observed,
                "{scope}"
            );
            if scope != "missing" {
                assert_eq!(observation.is_some(), observed, "{scope}");
            }
        }
    }
    #[test]
    fn pipeline_terminal_decisions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let common = root.join(".git");
        let receipt = root.join(".dev/pipeline/terminal/preflight.receipt.md");
        let open = |invocation: &str| {
            begin(
                &common,
                BeginInput {
                    phase: "pipeline".into(),
                    plan_scope: None,
                    invocation_id: invocation.into(),
                    run_id: Some("terminal-run".into()),
                    worktree: root.clone(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: None,
                },
            )
            .unwrap()
            .operation_id
        };
        let finish =
            |stop| end_pipeline_operation(&common, &receipt, "terminal-run", stop).unwrap();
        assert_eq!(finish(None), None);

        let first = open("first");
        assert_eq!(
            open("checkpoint"),
            first,
            "an unfinished operation is reused"
        );
        assert_eq!(finish(Some("retry-ceiling")), Some(first.clone()));
        assert_eq!(finish(Some("retry-ceiling")), None);
        end(&common, &first, "stopped", None, Some("retry-ceiling")).unwrap();
        for (status, reason) in [("stopped", Some("design-defect")), ("completed", None)] {
            assert!(end(&common, &first, status, None, reason)
                .unwrap_err()
                .to_string()
                .contains("already ended with different content"));
        }
        assert!(end(&common, &first, "stopped", None, Some("unlisted")).is_err());

        let second = open("resumed");
        assert_ne!(second, first, "a terminal stop needs a new operation");
        assert_eq!(finish(None), Some(second.clone()));
        let record = EvidenceStore::open(&common)
            .unwrap()
            .read(&entry_id(&second).unwrap(), &format!("{second}-end"))
            .unwrap();
        assert_eq!(record.content["status"], "completed");
        assert!(record.content["reason"].is_null());
    }
    /// Writes one host attempt of the scope and returns its manifest and shared snapshot.
    fn host_attempt_files(
        root: &Path,
        attempt: &str,
        task: &str,
        phase: &str,
        terminal: &str,
        snapshot_bytes: &str,
    ) -> (PathBuf, PathBuf) {
        use dispatch::host_attempt_state::HostAttemptState;

        let directory = root.join(".dev/pipeline/scope").join(task);
        let attempts = directory.join("host-attempts");
        fs::create_dir_all(&attempts).unwrap();
        fs::create_dir_all(root.join(".dev/plans")).unwrap();
        let prompt = root.join(".dev/plans/scope.prompt.md");
        fs::write(&prompt, "# Plan\n").unwrap();
        let snapshot = directory.join(format!("{task}-{phase}.prompt.bak"));
        let spec = attempts.join(format!("{attempt}.spec.md"));
        let log = attempts.join(format!("{attempt}.log.md"));
        let manifest = attempts.join(format!("{attempt}.json"));
        let state: HostAttemptState = serde_json::from_value(json!({
            "attempt_id": attempt,
            "worktree": root,
            "prompt": prompt,
            "task": task,
            "phase": phase,
            "profile": "legacy_interactive",
            "run_id": "run",
            "host": "codex",
            "mode": "host-subagent",
            "spec_path": spec,
            "spec_sha256": digest_bytes(b"spec"),
            "receipt_path": directory.join("receipt.md"),
            "log_path": log,
            "snapshot_path": snapshot,
            "snapshot_sha256": digest_bytes(snapshot_bytes.as_bytes()),
            "started_at": "2026-11-13T10:00:00.000Z",
            "model": "test-model",
        }))
        .unwrap();
        fs::write(&manifest, state.encode_immutable().unwrap()).unwrap();
        fs::write(directory.join("receipt.md"), "receipt").unwrap();
        fs::write(&spec, "spec").unwrap();
        fs::write(&snapshot, snapshot_bytes).unwrap();
        fs::write(
            &log,
            format!(
                "GAL-DISPATCH-LOG v1\ntimestamp_start: {}\nattempt_id: {attempt}\nexecutor: host-subagent\nhost: codex\nphase: {phase}\ntask_id: {task}\nterminal_state: {terminal}\n---STDOUT---\n",
                state.started_at
            ),
        )
        .unwrap();
        (manifest, snapshot)
    }

    fn collect_host_sources(root: &Path) -> Result<CollectedSources, CaptureError> {
        archive_source_files(
            &root.join(".git"),
            root,
            "run",
            "scope",
            &BTreeSet::new(),
            ARCHIVE_SCHEMA,
            None,
        )
    }

    #[test]
    fn finalize_review_host_attempt_archive_accepts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        let review = "finalize-review";
        let (abandoned, review_snapshot) =
            host_attempt_files(&root, "host_1_1", review, review, "abandoned", "review");
        let (first, _) =
            host_attempt_files(&root, "host_1_2", "task-a", "test", "abandoned", "one");
        let (second, shared) =
            host_attempt_files(&root, "host_1_3", "task-a", "test", "completed", "two");
        let (implement, _) = host_attempt_files(
            &root,
            "host_1_4",
            "task-a",
            "implement",
            "completed",
            "three",
        );
        let (audit, _) =
            host_attempt_files(&root, "host_1_5", "task-a", "audit", "completed", "four");

        let collected = collect_host_sources(&root).unwrap();

        // The abandoned review attempt never wrote its receipt.
        let unwritten = review_snapshot.with_file_name("receipt.md");
        fs::remove_file(&unwritten).unwrap();

        let collected_paths = collect_host_sources(&root).unwrap().files;
        assert!(!collected_paths.contains(&unwritten));
        for path in [
            &abandoned,
            &first,
            &second,
            &implement,
            &audit,
            &review_snapshot,
            &shared,
        ] {
            assert!(collected.files.contains(path), "{path:?}");
        }
        assert!(collected.historical.is_empty());
        let items = read_archive_sources(&collected).unwrap();
        let archived: Vec<_> = items.iter().filter(|item| item.path == shared).collect();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].class, SourceClass::Live);
        assert_eq!(archived[0].original_sha256, Some(digest_bytes(b"two")));
        let manifest = items.iter().find(|item| item.path == first).unwrap();
        assert!(manifest
            .content
            .as_ref()
            .unwrap()
            .contains(&digest_bytes(b"one")));
    }

    #[test]
    fn finalize_review_host_attempt_archive_refuses() {
        let review = "finalize-review";
        for (case, expected) in [
            ("review-task", "identity mismatch"),
            ("review-phase", "identity mismatch"),
            ("claim", "close claim"),
            ("review-started", "not terminated"),
            ("started-snapshot", "digest mismatch"),
            ("spec", "digest mismatch"),
            ("review-completed-receipt", "uncovered registered source"),
            (
                "review-abandoned-other-record",
                "uncovered registered source",
            ),
            ("task-abandoned-receipt", "uncovered registered source"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            fs::create_dir_all(root.join(".git")).unwrap();
            let (task, phase) = match case {
                "review-task" => (review, "test"),
                "review-phase" => ("task-a", review),
                "started-snapshot" | "spec" | "task-abandoned-receipt" => ("task-a", "test"),
                _ => (review, review),
            };
            let terminal = if case.contains("started") {
                "started"
            } else if case.contains("abandoned") {
                "abandoned"
            } else {
                "completed"
            };
            let (manifest, snapshot) =
                host_attempt_files(&root, "host_1_1", task, phase, terminal, "snapshot");
            match case {
                "claim" => fs::create_dir(manifest.with_extension("close-claim")).unwrap(),
                "started-snapshot" => fs::write(snapshot, "later").unwrap(),
                "spec" => {
                    fs::write(manifest.with_extension("spec.md"), "changed").unwrap();
                }
                "review-completed-receipt" | "task-abandoned-receipt" => {
                    fs::remove_file(snapshot.with_file_name("receipt.md")).unwrap();
                }
                // Another record naming the unwritten receipt still refuses.
                "review-abandoned-other-record" => {
                    let receipt = snapshot.with_file_name("receipt.md");
                    fs::remove_file(&receipt).unwrap();
                    fs::write(
                        snapshot.with_file_name("other.json"),
                        json!({"receipt_path":receipt}).to_string(),
                    )
                    .unwrap();
                }
                _ => {}
            }
            let error = collect_host_sources(&root).err().unwrap().to_string();
            assert!(error.contains(expected), "{case}: {error}");
        }
    }

    #[test]
    fn report_boundary_proof_keeps_digests_only() {
        let source = |content: Option<&str>| ArchivedSource {
            class: SourceClass::Live,
            path: PathBuf::from("plan.md"),
            original_sha256: Some(digest_bytes(b"plan")),
            original_length: 4,
            content: content.map(str::to_owned),
            archived_sha256: Some(digest_bytes(b"plan")),
        };
        let proof = |schema_version: u32, content: Option<&str>| {
            let archive_set = vec![source(content)];
            ArchiveProof {
                schema_version,
                run_id: "run".into(),
                source_worktree: PathBuf::from("root"),
                boundary: "pipeline-clean".into(),
                plan: PathBuf::from("plan.md"),
                scope: "plan".into(),
                source_set_id: source_set_digest(schema_version, &archive_set).unwrap(),
                terminal_operation_id: "archive-op".into(),
                prior_proof: None,
                redaction_rule_version: "archive-redaction-v1".into(),
                redaction_scope: "all".into(),
                closure_markers: BTreeMap::new(),
                archive_set,
                to_delete_set: BTreeSet::new(),
                collector_versions: json!({}),
            }
            .to_value()
        };
        let boundary = ArchiveProof::from_value(proof(3, None)).unwrap();
        assert!(holds_source(&boundary, &boundary.archive_set[0]));
        assert!(ArchiveProof::from_value(proof(3, Some("plan"))).is_err());
        assert!(ArchiveProof::from_value(proof(2, None)).is_err());
        let full = ArchiveProof::from_value(proof(2, Some("plan"))).unwrap();
        assert!(full.schema_version < BOUNDARY_SCHEMA);
    }

    #[test]
    fn link_descriptor_compatibility() {
        use gal_foundation::platform::create_dir_link;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        // Link creation on Windows needs paths without the verbatim prefix.
        let scope = temp.path().join("scope");
        let task = scope.join("task");
        let auxiliary = task.join("red-proof");
        fs::create_dir_all(&auxiliary).unwrap();
        fs::create_dir_all(temp.path().join("first")).unwrap();
        fs::create_dir_all(temp.path().join("second")).unwrap();
        let link = auxiliary.join("current");
        create_dir_link(&temp.path().join("first"), &link).unwrap();

        // Only a task whose recorded attempts all terminated may hold the node.
        let log = task.join("attempt.log");
        let refused = || check_auxiliary_link(&scope, &link).unwrap_err().to_string();
        assert!(refused().contains("undeterminable"));
        fs::write(&log, "GAL-DISPATCH-LOG v1\nterminal_state:  started\n").unwrap();
        assert!(refused().contains("nonterminated"));
        fs::write(
            &log,
            "GAL-DISPATCH-LOG v1\nterminal_state:  completed\n---STDOUT---\n",
        )
        .unwrap();
        check_auxiliary_link(&scope, &link).unwrap();
        fs::create_dir_all(task.join("host-attempts")).unwrap();
        fs::write(task.join("host-attempts/host.json"), "{}").unwrap();
        assert!(refused().contains("undeterminable"));
        fs::remove_file(task.join("host-attempts/host.json")).unwrap();
        for outside in [
            auxiliary.clone(),
            task.join("current"),
            scope.join("current"),
        ] {
            assert!(
                check_auxiliary_link(&scope, &outside).is_err(),
                "{outside:?}"
            );
        }

        let node = read_link_node(&link).unwrap();
        assert!(LINK_KINDS.contains(&node.kind));
        assert!(read_link_node(&auxiliary).is_err());
        let item = node.archived(&link).unwrap();
        assert_eq!(item.original_sha256, Some(node.original_digest()));
        node.remove(&link).unwrap();
        create_dir_link(&temp.path().join("second"), &link).unwrap();
        assert_ne!(
            read_link_node(&link).unwrap().original_digest(),
            node.original_digest()
        );

        let proof = |schema_version, item| ArchiveProof {
            schema_version,
            run_id: "run".into(),
            source_worktree: root.clone(),
            boundary: "pipeline-clean".into(),
            plan: root.join("plan.md"),
            scope: "scope".into(),
            source_set_id: String::new(),
            terminal_operation_id: "archive-operation".into(),
            prior_proof: None,
            redaction_rule_version: "archive-redaction-v1".into(),
            redaction_scope: "all".into(),
            closure_markers: BTreeMap::new(),
            archive_set: vec![item],
            to_delete_set: BTreeSet::new(),
            collector_versions: json!({}),
        };
        let plain = archived_source(SourceClass::Live, &root.join("plan.md"), b"plain\n").unwrap();
        let old = proof(1, plain).to_value();
        let reread = ArchiveProof::from_value(old.clone()).unwrap();
        assert_eq!(reread.to_value(), old);
        assert_eq!(
            source_set_digest(1, &reread.archive_set).unwrap(),
            digest_bytes(
                &archive_json(&json!([[
                    root.join("plan.md"),
                    digest_bytes(b"plain\n"),
                    6
                ]]))
                .unwrap()
            )
        );

        let current = proof(ARCHIVE_SCHEMA, item).to_value();
        let reread = ArchiveProof::from_value(current.clone()).unwrap();
        assert_eq!(reread.to_value(), current);
        let identity = source_set_digest(ARCHIVE_SCHEMA, &reread.archive_set).unwrap();
        for field in ["original_sha256", "archived_sha256"] {
            let mut tampered = current.clone();
            tampered["archive_set"][0][field] = json!(digest_bytes(b"tampered"));
            let tampered = ArchiveProof::from_value(tampered).unwrap();
            assert_ne!(
                source_set_digest(ARCHIVE_SCHEMA, &tampered.archive_set).unwrap(),
                identity,
                "{field}"
            );
        }
        let refusals: [(&str, Value); 6] = [
            ("class", json!("socket")),
            ("extra", json!(true)),
            ("content", Value::Null),
            ("original_sha256", Value::Null),
            (
                "content",
                json!(r#"{"link_kind":"mount","target":"x","lossy":false}"#),
            ),
            (
                "content",
                json!(r#"{"link_kind":"unix-symlink","target":"x","lossy":false,"data":1}"#),
            ),
        ];
        for (field, value) in refusals {
            let mut refused = current.clone();
            refused["archive_set"][0][field] = value;
            assert!(ArchiveProof::from_value(refused).is_err(), "{field}");
        }
        let mut older = current;
        older["schema_version"] = json!(1);
        assert!(ArchiveProof::from_value(older).is_err());
    }
    #[test]
    fn historical_source_versions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.invalid",
                    "-c",
                    "core.autocrlf=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        let plan = root.join("plan.md");
        let commit = |text: &str| {
            fs::write(&plan, text).unwrap();
            git(&["add", "plan.md"]);
            git(&["commit", "-q", "-m", text.trim()]);
            git(&["rev-parse", "HEAD"])
        };
        commit("older\n");
        let base = commit("base\n");
        commit("middle\n");
        commit("latest\n");
        fs::write(&plan, "working\n").unwrap();

        let collect = |content: Value, git_base: Option<&str>| {
            let mut files = BTreeSet::new();
            let mut historical = HistoricalSources::new();
            let mut missing = BTreeSet::new();
            recorded_source_versions(
                &content,
                &root,
                git_base,
                &mut files,
                &mut historical,
                &mut missing,
                &mut RemovedSources {
                    prior: None,
                    referenced: BTreeMap::new(),
                    origin: None,
                },
            )
            .map(|()| (historical, missing))
        };
        let recorded =
            |text: &str| json!({"source_path":plan,"source_sha256":digest_bytes(text.as_bytes())});
        // Committed versions are rebuilt from the base tree and later commits only.
        for text in ["base\n", "middle\n", "latest\n", "working\n"] {
            let (historical, missing) = collect(recorded(text), Some(&base)).unwrap();
            assert!(missing.is_empty(), "{text}");
            assert_eq!(historical.values().next().unwrap(), text.as_bytes());
        }
        assert_eq!(
            collect(recorded("older\n"), Some(&base)).unwrap().1.len(),
            1
        );
        assert!(collect(recorded("older\n"), None).unwrap().1.is_empty());
        let (_, missing) = collect(recorded("never\n"), None).unwrap();
        assert!(missing
            .iter()
            .next()
            .unwrap()
            .contains(&digest_bytes(b"never\n")));

        let mut snapshot = recorded("never\n");
        snapshot["source_snapshot"] = json!("never\n");
        assert!(collect(snapshot.clone(), None).unwrap().1.is_empty());
        snapshot["source_snapshot"] = json!("tampered\n");
        assert!(collect(snapshot, None)
            .unwrap_err()
            .to_string()
            .contains("snapshot mismatch"));
        let mut bound = recorded("never\n");
        bound["documentation_binding"] = json!({"source_snapshot":"never\n"});
        assert!(collect(bound, None).unwrap().1.is_empty());

        let live = archived_source(SourceClass::Live, &plan, b"working\n").unwrap();
        let earlier = archived_source(SourceClass::Historical, &plan, b"base\n").unwrap();
        let sources = [live, earlier];
        let proof = |schema_version| ArchiveProof {
            schema_version,
            run_id: "run".into(),
            source_worktree: root.clone(),
            boundary: "pipeline-clean".into(),
            plan: plan.clone(),
            scope: "plan".into(),
            source_set_id: String::new(),
            terminal_operation_id: "archive-operation".into(),
            prior_proof: None,
            redaction_rule_version: "archive-redaction-v1".into(),
            redaction_scope: "all".into(),
            closure_markers: BTreeMap::new(),
            archive_set: vec![archived_source(SourceClass::Live, &plan, b"working\n").unwrap()],
            to_delete_set: BTreeSet::new(),
            collector_versions: json!({}),
        };
        let first = &sources[0];
        assert_eq!(
            source_set_digest(1, &sources[..1]).unwrap(),
            digest_bytes(
                &archive_json(&json!([(
                    &first.path,
                    &first.original_sha256,
                    first.original_length
                )]))
                .unwrap()
            )
        );
        assert_ne!(
            source_set_digest(1, &sources[..1]).unwrap(),
            source_set_digest(ARCHIVE_SCHEMA, &sources[..1]).unwrap()
        );
        let mut relabelled =
            vec![archived_source(SourceClass::Historical, &plan, b"working\n").unwrap()];
        assert_ne!(
            source_set_digest(ARCHIVE_SCHEMA, &relabelled).unwrap(),
            source_set_digest(ARCHIVE_SCHEMA, &sources[..1]).unwrap()
        );
        relabelled[0].class = SourceClass::Live;
        relabelled[0].archived_sha256 = None;
        assert_ne!(
            source_set_digest(ARCHIVE_SCHEMA, &relabelled).unwrap(),
            source_set_digest(ARCHIVE_SCHEMA, &sources[..1]).unwrap()
        );

        let old = proof(1).to_value();
        assert!(old["archive_set"][0].get("class").is_none());
        assert_eq!(
            ArchiveProof::from_value(old.clone()).unwrap().to_value(),
            old
        );
        let current = proof(ARCHIVE_SCHEMA).to_value();
        assert_eq!(current["archive_set"][0]["class"], "live");
        assert_eq!(
            ArchiveProof::from_value(current.clone())
                .unwrap()
                .to_value(),
            current
        );
        let mut unknown_class = current.clone();
        unknown_class["archive_set"][0]["class"] = json!("other");
        let mut classless = current.clone();
        classless["archive_set"][0]
            .as_object_mut()
            .unwrap()
            .remove("class");
        let mut old_with_class = old;
        old_with_class["archive_set"][0]["class"] = json!("live");
        let mut future = current;
        future["schema_version"] = json!(ARCHIVE_SCHEMA + 1);
        for refused in [unknown_class, classless, old_with_class, future] {
            assert!(ArchiveProof::from_value(refused).is_err());
        }
    }
    use super::*;
    use pipeline::report::{
        freeze_inputs,
        metrics::{correction_effectiveness, CorrectionEffectiveness},
        FreezeError,
    };

    thread_local! {
        static CORRECTION_CALCULATION: std::cell::RefCell<Option<(MetricInput, String, CorrectionScope)>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn observe_correction_effectiveness(
        input: &MetricInput,
        population: &str,
        scope: CorrectionScope,
    ) -> Result<CorrectionEffectiveness, FreezeError> {
        CORRECTION_CALCULATION.set(Some((input.clone(), population.into(), scope)));
        correction_effectiveness(input, population, scope)
    }

    #[test]
    fn correction_registration_passes_the_frozen_project_inputs_on_replay() {
        for (reference, expected_ids, status) in [
            ("legacy-event", vec!["root-attempt"], "known"),
            ("late-alias", vec![], "unknown"),
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let worktree = fixture.path().canonicalize().unwrap();
            let common = worktree.join(".git");
            fs::create_dir(&common).unwrap();
            fs::create_dir_all(worktree.join(".dev")).unwrap();
            let register = b"# Mistake Register\n";
            fs::write(worktree.join(".dev/mistake-register.md"), register).unwrap();
            let store = EvidenceStore::open(&common).unwrap();
            let mut original = event(
                "fixture-run",
                "source-op",
                "legacy-event",
                "pipeline",
                "attempt",
                json!({"status":"failed","executor_terminal_state":"failed"}),
            );
            original.attempt_id = Some("root-attempt".into());
            original.recorded_at_unix_ms = 1500;
            store.publish(&original).unwrap();
            let input = correction_input(
                &serde_json::to_vec(&json!({
                    "schema_version": 1, "correction_id": "safer-rule", "revision": 1,
                    "incident_ids": [reference], "mechanism": null,
                    "rule": {"rule_id": "protect-source", "version": "1", "effective_at": 1000,
                        "evidence_refs": [{"evidence_id": original.event_id,
                            "sha256": record_digest(&original).unwrap()}]},
                    "verification": {"status": "unknown", "evidence_refs": []},
                    "register_sha256": digest_bytes(register)
                }))
                .unwrap(),
            )
            .unwrap();
            let first = register_correction(&common, &worktree, input.clone()).unwrap();
            let first_calculation = CORRECTION_CALCULATION.take().unwrap();
            let operation = first["operation_id"].as_str().unwrap();
            let entry = entry_id(operation).unwrap();
            let correction = store
                .read(&entry, first["record_id"].as_str().unwrap())
                .unwrap();
            let cutoff = correction.recorded_at_unix_ms;
            let path = common
                .join("gal/evidence/v1")
                .join(&entry)
                .join("evidence")
                .join(format!("{}.record.json", correction.event_id));
            let original_bytes = fs::read(&path).unwrap();

            let mut frozen = freeze_inputs(&common, &entry).unwrap();
            assert!(frozen.cutoff_unix_ms >= cutoff);
            frozen.cutoff_unix_ms = cutoff;
            let end_id = format!("{operation}-end");
            frozen.records.retain(|record| record.event_id != end_id);
            frozen
                .scoped_evidence
                .retain(|source| source.event_id != end_id);
            frozen.evidence_ids.remove(&end_id);
            frozen.verify(&common).unwrap();
            let pure_input = MetricInput::from_frozen(&frozen).unwrap();

            let mut late = original.clone();
            late.operation_id = "late-op".into();
            late.event_id = "late-alias".into();
            late.attempt_id = Some("late-attempt".into());
            late.recorded_at_unix_ms = cutoff + 1;
            store.publish(&late).unwrap();
            assert_eq!(store.read(&late.run_id, &late.event_id).unwrap(), late);
            let replay = register_correction(&common, &worktree, input).unwrap();
            let replay_calculation = CORRECTION_CALCULATION.take().unwrap();

            let scoped_digests = |input: &MetricInput| {
                input
                    .evidence
                    .iter()
                    .map(|(source, _)| {
                        (
                            source.scope.clone(),
                            source.event_id.clone(),
                            source.digest.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let project_scope = CorrectionScope::Project;
            let pure_sources = scoped_digests(&pure_input);
            assert_eq!(pure_sources.len(), 3);
            for (actual, population, scope) in [first_calculation, replay_calculation] {
                assert_eq!(population, "actual");
                assert_eq!(scope, project_scope);
                assert_eq!(actual.run_id, pure_input.run_id);
                assert_eq!(actual.cutoff_unix_ms, cutoff);
                assert_eq!(actual.cutoff_unix_ms, pure_input.cutoff_unix_ms);
                assert_eq!(scoped_digests(&actual), pure_sources);
            }
            eprintln!(
                "{reference}: {project_scope:?} at {cutoff}, scoped evidence {pure_sources:?}"
            );

            let report = correction_effectiveness(&pure_input, "actual", project_scope).unwrap();
            let [assessment] = report.corrections.as_slice() else {
                panic!("expected one correction assessment");
            };
            let pure_ids: Vec<_> = assessment
                .canonical_incident_ids
                .iter()
                .map(|incident| incident.incident_id())
                .collect();
            assert_eq!(pure_ids, expected_ids);
            assert_eq!(assessment.confirmed_count, 0);
            if pure_ids.is_empty() {
                let [candidate] = assessment.candidates.as_slice() else {
                    panic!("expected one unresolved candidate");
                };
                assert_eq!(candidate.reference, reference);
                assert!(candidate.incident.is_none());
            }
            for cli in [&first, &replay] {
                assert_eq!(cli["association"]["source_association"], status);
                assert_eq!(cli["association"]["source_incident_ids"], json!(pure_ids));
                assert_eq!(
                    cli["association"]["recurrence_count"],
                    assessment.confirmed_count
                );
            }
            assert_eq!(first, replay);
            assert_eq!(fs::read(path).unwrap(), original_bytes);
        }
    }

    #[test]
    fn finalize_archive_guard_distinguishes_plans_in_the_same_worktree() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let closures = archive_root(&root).join("closures");
        fs::create_dir_all(&closures).unwrap();
        let marker = closures.join("archived.json");
        fs::write(
            &marker,
            json!({"source_worktree": root, "scope": "previous-plan", "boundary": "pipeline-clean"})
                .to_string(),
        )
        .unwrap();

        assert!(refuse_closed_worktree(&root, &root, Some("next-plan"), None).is_ok());
        assert!(refuse_closed_worktree(&root, &root, Some("previous-plan"), None).is_err());
        assert!(refuse_closed_worktree(&root, &root, None, None).is_ok());

        // A legacy marker without a proof, and a marker without a scope, close everything.
        for legacy in [
            json!({"source_worktree": root, "scope": "previous-plan"}),
            json!({"source_worktree": root}),
            json!({"source_worktree": root, "boundary": "pipeline-clean"}),
        ] {
            fs::write(&marker, legacy.to_string()).unwrap();
            assert!(
                refuse_closed_worktree(&root, &root, Some("next-plan"), None).is_err(),
                "{legacy}"
            );
            assert!(refuse_closed_worktree(&root, &root, None, None).is_err());
        }
    }

    #[test]
    fn closure_boundary_isolation() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let closures = archive_root(&root).join("closures");
        let proofs = archive_root(&root).join("proofs");
        fs::create_dir_all(&closures).unwrap();
        fs::create_dir_all(&proofs).unwrap();
        let marker = closures.join("archived.json");
        let covers = |scope| refuse_closed_worktree(&root, &root, scope, None).is_err();
        let write_marker = |value: Value| {
            let bytes = value.to_string().into_bytes();
            fs::write(&marker, &bytes).unwrap();
            bytes
        };
        for (boundary, whole) in [
            (json!("pipeline-clean"), false),
            (json!("worktree-remove"), true),
            (json!("unlisted"), true),
            (Value::Null, true),
        ] {
            write_marker(json!({"source_worktree":root,"scope":"first","boundary":boundary}));
            assert!(covers(Some("first")), "{boundary}");
            assert_eq!(covers(Some("second")), whole, "{boundary}");
            assert_eq!(covers(None), whole, "{boundary}");
        }

        let publish = |boundary: &str, run: &str, bytes: &[u8]| {
            let proof = ArchiveProof {
                schema_version: ARCHIVE_SCHEMA,
                run_id: run.into(),
                source_worktree: root.clone(),
                boundary: boundary.into(),
                plan: root.join("first.md"),
                scope: "first".into(),
                source_set_id: source_set_digest(ARCHIVE_SCHEMA, &[]).unwrap(),
                terminal_operation_id: "archive-operation".into(),
                prior_proof: None,
                redaction_rule_version: "archive-redaction-v1".into(),
                redaction_scope: "all".into(),
                closure_markers: BTreeMap::from([(marker.clone(), digest_bytes(bytes))]),
                archive_set: Vec::new(),
                to_delete_set: BTreeSet::new(),
                collector_versions: json!({}),
            };
            let bytes = archive_json(&proof.to_value()).unwrap();
            let path = proofs.join(format!("{}.json", digest_bytes(&bytes)));
            fs::write(&path, bytes).unwrap();
            path
        };
        let legacy = write_marker(json!({"source_worktree":root,"run_id":"run","scope":"first"}));
        assert!(covers(Some("second")));
        // A proof of another root or scope proves nothing either.
        for (field, value) in [
            ("source_worktree", json!(root.join("elsewhere"))),
            ("scope", json!("second")),
        ] {
            let matching = publish("pipeline-clean", "run", &legacy);
            let mut proof: Value = serde_json::from_slice(&fs::read(&matching).unwrap()).unwrap();
            proof[field] = value;
            fs::remove_file(matching).unwrap();
            let bytes = archive_json(&proof).unwrap();
            let other = proofs.join(format!("{}.json", digest_bytes(&bytes)));
            fs::write(&other, bytes).unwrap();
            assert!(covers(Some("second")), "{field}");
            fs::remove_file(other).unwrap();
        }
        // A proof of another run or another marker generation proves nothing.
        publish("pipeline-clean", "other-run", &legacy);
        let earlier = publish("pipeline-clean", "run", b"earlier generation");
        assert!(covers(Some("second")));
        fs::remove_file(earlier).unwrap();
        let proof = publish("pipeline-clean", "run", &legacy);
        assert!(!covers(Some("second")));
        assert!(!covers(None));
        assert!(covers(Some("first")));
        // A revoked proof proves nothing.
        let revoked = archive_root(&root).join("revoked");
        fs::create_dir_all(&revoked).unwrap();
        let withdrawn = revoked.join(proof.file_name().unwrap());
        fs::write(&withdrawn, "{}").unwrap();
        assert!(covers(Some("second")));
        fs::remove_file(withdrawn).unwrap();
        // Any second matching proof is ambiguous, including an earlier whole-worktree archive
        // whose marker a later archive overwrote. A changed proof is not verifiable.
        for bytes in [legacy.as_slice(), b"overwritten marker"] {
            let second = publish("worktree-remove", "run", bytes);
            assert!(covers(Some("second")));
            assert!(covers(None));
            fs::remove_file(second).unwrap();
        }
        fs::write(&proof, "changed").unwrap();
        assert!(covers(Some("second")));
        assert_eq!(fs::read(&marker).unwrap(), legacy);

        // An operation without a run belongs to a scope only through a receipt in that scope.
        let record = |kind: &str, content: Value| {
            event(
                "entry-unbound",
                "op-unbound",
                kind,
                "planning",
                kind,
                content,
            )
        };
        let mut records = vec![record("operation-begin", json!({}))];
        let claim = |records: &[EvidenceRecord], scope| {
            unbound_operation_receipt_claim(records, "op-unbound", &root, scope)
        };
        assert_eq!(claim(&records, "first"), None);
        fs::create_dir_all(root.join(dispatch::dispatch::PIPELINE_ROOT)).unwrap();
        records.push(record(
            "gate-result",
            json!({"receipt_path":format!("{}/first/gate.receipt.md", dispatch::dispatch::PIPELINE_ROOT)}),
        ));
        assert_eq!(claim(&records, "first"), Some(true));
        assert_eq!(claim(&records, "second"), Some(false));
    }
    #[test]
    fn run_association_recovers_and_rejects_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let scope = root.path().join("scope");
        fs::create_dir_all(&scope).unwrap();
        let receipt = scope.join("preflight.receipt.md");
        fs::write(&receipt, "overall: fail\n").unwrap();
        assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::None);
        associate_run(root.path(), &receipt, "run-one", "op-one").unwrap();
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-one".into())
        );
        fs::write(&receipt, "run_id: run-two\n").unwrap();
        assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::Unknown);
        fs::write(&receipt, "run_id: run-one\n").unwrap();
        fs::write(
            scope.join("coordinator.json"),
            r#"{"accounting_run":{"run_id":"run-one"}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-one".into())
        );
        fs::write(
            scope.join("coordinator.json"),
            r#"{"accounting_run":{"run_id":"run-two"}}"#,
        )
        .unwrap();
        assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::Unknown);

        // The same run associates again without a new generation.
        associate_run(root.path(), &receipt, "run-one", "op-repeat").unwrap();
        let store = EvidenceStore::open(root.path()).unwrap();
        assert_eq!(run_generations(&store, &receipt).unwrap().len(), 1);
        // A different run is stored as the next generation.
        associate_run(root.path(), &receipt, "run-two", "op-two").unwrap();
        assert_eq!(run_generations(&store, &receipt).unwrap().len(), 2);
        fs::write(&receipt, "run_id: run-two\n").unwrap();
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-two".into())
        );
    }

    #[test]
    fn report_generation_resolves_each_run_by_exact_identity() {
        let root = tempfile::tempdir().unwrap();
        let scope = root.path().join("scope");
        fs::create_dir_all(&scope).unwrap();
        let receipt = scope.join("preflight.receipt.md");
        let store = EvidenceStore::open(root.path()).unwrap();
        let find = |run: &str| lookup_run_generation(root.path(), &receipt, run).unwrap();
        assert_eq!(find("run-one"), None);

        // An association written by an earlier binary is the first generation.
        let legacy = event(
            &scope_entry(&receipt),
            "op-one",
            "run-association",
            "pipeline",
            "run-association",
            json!({"run_id":"run-one"}),
        );
        store.publish(&legacy).unwrap();
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-one".into())
        );

        associate_run(root.path(), &receipt, "run-two", "op-two").unwrap();
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-two".into())
        );
        assert_eq!(find("run-one"), Some(legacy.clone()));
        let second = find("run-two").unwrap();
        assert_eq!(second.operation_id, "op-two");
        assert_eq!(find("run-three"), None);

        // Associating an earlier run again neither rewrites it nor makes it current.
        associate_run(root.path(), &receipt, "run-one", "op-late").unwrap();
        assert_eq!(run_generations(&store, &receipt).unwrap(), [legacy, second]);
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-two".into())
        );
    }

    #[test]
    fn report_generation_import_lists_unowned_markers_as_gaps() {
        let root = tempfile::tempdir().unwrap();
        let common = root.path().join("common");
        fs::create_dir_all(&common).unwrap();
        let store = EvidenceStore::open(&common).unwrap();
        let markers = root.path().join(".dev/pipeline/usage-gap");
        fs::create_dir_all(&markers).unwrap();
        let write = |name: &str, body: &str| {
            let path = markers.join(name);
            fs::write(&path, body).unwrap();
            path
        };
        let current = write("a.json", r#"{"invocation_id":"current","reason":"x"}"#);
        let first = write("b.json", r#"{"invocation_id":"first","reason":"y"}"#);
        let foreign = write("c.json", r#"{"invocation_id":"foreign","reason":"z"}"#);
        let unnamed = write("d.json", r#"{"reason":"unnamed"}"#);
        let broken = write("e.json", "not json");
        let unowned = [foreign, unnamed, broken];
        let kept: Vec<_> = unowned.iter().map(|path| fs::read(path).unwrap()).collect();
        let input = BeginInput {
            phase: "pipeline".into(),
            invocation_id: "current".into(),
            run_id: None,
            worktree: root.path().to_path_buf(),
            host: "gal".into(),
            host_session: None,
            owner_pid: None,
            plan_scope: None,
        };
        let begin_content = json!({"invocation_id":"first"});
        let gaps = import_markers(&store, "entry-one", "op-one", &input, &begin_content).unwrap();
        assert_eq!(gaps, unowned);
        assert!(!current.exists());
        assert!(!first.exists());
        let after: Vec<_> = gaps.iter().map(|path| fs::read(path).unwrap()).collect();
        assert_eq!(after, kept);
        let mut imported: Vec<_> = entries(&store, "entry-one")
            .unwrap()
            .into_iter()
            .map(|record| record.content["invocation_id"].as_str().unwrap().to_owned())
            .collect();
        imported.sort();
        assert_eq!(imported, ["current", "first"]);
    }

    #[test]
    fn receipt_only_run_is_recovered_and_coordinator_only_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let scope = root.path().join("scope");
        fs::create_dir_all(&scope).unwrap();
        let receipt = scope.join("preflight.receipt.md");
        fs::write(&receipt, "run_id: run-one\n").unwrap();
        assert_eq!(
            resolve_run(root.path(), &receipt),
            RunAssociation::Bound("run-one".into())
        );
        fs::write(&receipt, "overall: fail\n").unwrap();
        fs::write(
            scope.join("coordinator.json"),
            r#"{"accounting_run":{"run_id":"run-one"}}"#,
        )
        .unwrap();
        assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::Unknown);
    }

    #[test]
    fn receipt_freshness_preserves_unknown_for_unparseable_fields() {
        for (text, actual, reason) in [
            ("", json!({}), "receipt-has-no-expiration"),
            ("expires_at: invalid\n", json!({}), "unparseable-expiration"),
            (
                "expires_at: 1\nexpires_at: 2\n",
                json!({}),
                "duplicate-receipt-field",
            ),
            (
                "expires_at: 1\n",
                Value::Null,
                "receipt-envelope-unavailable",
            ),
        ] {
            let facts = receipt_freshness(text, &Value::Null, &actual);
            assert_eq!(facts["expiration"]["status"], "unknown");
            assert_eq!(facts["expiration"]["reason"], reason);
        }
        let facts = receipt_freshness(
            "overall: pass\noverall: fail\nprompt_sha256: a\nprompt_sha256: b\n",
            &Value::Null,
            &json!({}),
        );
        for condition in ["prompt_sha256", "receipt_verdict"] {
            assert_eq!(facts[condition]["status"], "unknown");
            assert_eq!(facts[condition]["reason"], "duplicate-receipt-field");
        }
        assert_eq!(
            facts["prompt_sha256"]["observed_fields"]["prompt_sha256"],
            json!(["a", "b"])
        );
    }

    #[test]
    fn report_entry_parent_refuses_closed_bound_and_foreign_chains() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let common = root.join(".git");
        let prompt = root.join(".dev/plans/entry.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::write(&prompt, "# Entry\n").unwrap();
        let attempt = |parent: Option<&str>, exit: gal_engine::ExitCode, bind: Option<&str>| {
            let mut observation = PipelineObservation::start(&root, &prompt, json!({})).unwrap();
            if let Some(run) = bind {
                observation
                    .pipeline_operation(run, &root, None, None)
                    .unwrap();
            }
            observation.finish_entry(
                exit,
                json!({}),
                EntryNote {
                    kind: "preflight",
                    prompt_sha256: digest_bytes(b"# Entry\n"),
                    root: parent.map(str::to_owned),
                    evidence: Value::Null,
                },
            )
        };
        let refused = gal_engine::ExitCode::Error;
        let passed = gal_engine::ExitCode::Success;
        let first = attempt(None, refused, None).unwrap();
        let scope = super::super::dispatch::resolve_scope(&prompt).unwrap();
        let parent = |id: &str, scope: &str| {
            check_entry_parent(&common, &root, scope, id).map_err(|error| error.0)
        };
        parent(&first, &scope).unwrap();
        let second = attempt(Some(&first), refused, None).unwrap();
        for (id, why) in [
            (second.as_str(), "is not the root"),
            ("op-UNKNOWN", "is not an operation id"),
            ("op-0000000000000000", "has no recorded preflight entry"),
        ] {
            assert!(parent(id, &scope).unwrap_err().contains(why), "{id}");
        }
        assert!(parent(&first, "other").unwrap_err().contains("another"));
        let unbound_pass = attempt(None, passed, None).unwrap();
        assert!(parent(&unbound_pass, &scope)
            .unwrap_err()
            .contains("is not a refusal"));

        let closed = attempt(None, refused, None).unwrap();
        EvidenceStore::open(&common)
            .unwrap()
            .publish(&event(
                &entry_id(&closed).unwrap(),
                &closed,
                TERMINAL_EVENT,
                "pipeline",
                TERMINAL_EVENT,
                json!({}),
            ))
            .unwrap();
        assert!(parent(&closed, &scope).unwrap_err().contains("is closed"));
        assert!(attempt(Some(&closed), refused, None).is_err());

        let repair = attempt(Some(&first), passed, Some("run-entry")).unwrap();
        let chain = EvidenceStore::open(&common)
            .unwrap()
            .read("run-entry", &format!("{first}-entry-chain"))
            .unwrap();
        assert_eq!(chain.content["members"], json!([first, second, repair]));
        assert!(parent(&first, &scope)
            .unwrap_err()
            .contains("already bound"));
        assert!(attempt(Some(&first), refused, None).is_err());
    }

    /// A committed worktree with one associated run and standalone receipts for it.
    struct TerminalFixture {
        _repo: tempfile::TempDir,
        root: PathBuf,
        common: PathBuf,
        prompt: PathBuf,
        scope: PathBuf,
        executable: String,
        head: String,
    }

    impl TerminalFixture {
        fn committed_run() -> Self {
            let repo = tempfile::tempdir().unwrap();
            let root = repo.path().canonicalize().unwrap();
            let git = |args: &[&str]| {
                let output = std::process::Command::new("git")
                    .current_dir(&root)
                    .args([
                        "-c",
                        "user.name=fixture",
                        "-c",
                        "user.email=fixture@example.test",
                    ])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{args:?}");
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            git(&["init", "-q"]);
            git(&["commit", "-q", "--allow-empty", "-m", "fixture"]);
            let head = git(&["rev-parse", "HEAD"]);
            let prompt = root.join(".dev/plans/capture.prompt.md");
            let scope = root.join(".dev/pipeline/capture");
            fs::create_dir_all(prompt.parent().unwrap()).unwrap();
            fs::create_dir_all(&scope).unwrap();
            fs::write(&prompt, "# Capture\n").unwrap();
            let executable = root.join("fixture-executable");
            fs::write(&executable, "fixture executable").unwrap();
            let fixture = Self {
                common: root.join(".git"),
                executable: super::super::pipeline_execution::binding_path_text(&executable),
                _repo: repo,
                root,
                prompt,
                scope,
                head,
            };
            fixture.write_terminal_receipt(
                "preflight.receipt.md",
                "standalone",
                "run_id: run-one\nAuthorization: Bearer fixture-credential\n",
            );
            fixture.write_terminal_receipt(
                "pipeline-handback-check.receipt.md",
                "standalone",
                &format!("decision: goal-verified\nhead: {}\n", fixture.head),
            );
            associate_run(
                &fixture.common,
                &fixture.scope.join("preflight.receipt.md"),
                "run-one",
                "op-one",
            )
            .unwrap();
            fixture
        }

        fn terminal_binding(&self, binding_scope: &str) -> pipeline::coordinator::ExecutionBinding {
            pipeline::coordinator::ExecutionBinding {
                version: pipeline::coordinator::ExecutionBinding::VERSION,
                binding_scope: binding_scope.into(),
                worktree_root: super::super::pipeline_execution::binding_path_text(&self.root),
                executable_path: self.executable.clone(),
                executable_sha256: digest_bytes(&fs::read(&self.executable).unwrap()),
            }
        }

        fn write_terminal_receipt(&self, name: &str, binding_scope: &str, body: &str) {
            let binding = self.terminal_binding(binding_scope);
            let coordinator = binding_scope.strip_prefix("coordinator:").map(|plan| {
                let path = self.scope.join("coordinator.json").canonicalize().unwrap();
                format!(
                    "plan_scope: {plan}\ncoordinator_path: {}\n",
                    path.to_string_lossy().replace('\\', "/")
                )
            });
            fs::write(
                self.scope.join(name),
                format!(
                    "binding_scope: {binding_scope}\nexecution_binding_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\n{}{body}",
                    binding.digest().unwrap(),
                    binding.executable_path,
                    binding.executable_sha256,
                    coordinator.unwrap_or_default(),
                ),
            )
            .unwrap();
        }

        fn state_bytes(run: &str) -> Vec<u8> {
            serde_json::to_vec(&json!({"accounting_run":{"run_id":run}})).unwrap()
        }

        fn end_run(&self, outcome: &str) -> Result<Value, CaptureError> {
            record_pipeline_terminal(&self.root, &self.prompt, "run-one", outcome)
        }

        fn is_retired(&self) -> bool {
            refuse_retired_run(&self.common, "run-one").is_err()
        }
    }

    #[test]
    fn report_terminal_handoff_binds_original_and_redacted_receipts() {
        let fixture = TerminalFixture::committed_run();
        let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
            "capture", "prompt", "task", "test",
        );
        state.profile = pipeline::coordinator::ContinuationProfile::CodexStopV1;
        state.activation_digest = Some("activation".into());
        state.execution_binding = Some(fixture.terminal_binding("coordinator:capture"));
        let coordinator = fixture.scope.join("coordinator.json");
        let coordinator_bytes = serde_json::to_vec(&state).unwrap();
        fs::write(&coordinator, &coordinator_bytes).unwrap();
        let handback = |head: &str, revision: u64| {
            fixture.write_terminal_receipt(
                "pipeline-handback-check.receipt.md",
                "coordinator:capture",
                &format!(
                    "decision: goal-verified\nhead: {head}\ncoordinator_revision: {revision}\ncoordinator_commit: none\n"
                ),
            )
        };
        let refused = |reason: &str| {
            let error = fixture.end_run("goal-verified").unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
            assert!(!fixture.is_retired());
            assert!(!archive_root(&fixture.common).join("closures").exists());
        };

        // A guarded run never accepts a standalone handback receipt.
        refused("guarded run needs a coordinator receipt");
        handback("0000000", state.revision);
        refused("handback receipt commit mismatch");
        handback(&fixture.head, state.revision + 1);
        refused("handback receipt coordinator mismatch");
        handback(&fixture.head, state.revision);
        fs::write(&fixture.executable, "rebuilt executable").unwrap();
        refused("receipt execution binding mismatch");
        fs::write(&fixture.executable, "fixture executable").unwrap();

        let preflight = fs::read(fixture.scope.join("preflight.receipt.md")).unwrap();
        let record = fixture.end_run("goal-verified").unwrap();
        assert_eq!(record["end_unix_ms"], record["cutoff_unix_ms"]);
        let handoff = &record["handoff"];
        assert_eq!(handoff["binding_scope"], "coordinator:capture");
        assert_eq!(handoff["coordinator_revision"], state.revision);
        assert_eq!(
            handoff["coordinator"]["original_sha256"],
            digest_bytes(&coordinator_bytes)
        );
        assert_eq!(
            handoff["preflight"]["original_sha256"],
            digest_bytes(&preflight)
        );
        let redacted = handoff["preflight"]["redacted"].as_str().unwrap();
        assert!(!redacted.contains("fixture-credential"), "{redacted}");
        assert_eq!(
            handoff["preflight"]["redacted_sha256"],
            digest_bytes(redacted.as_bytes())
        );
        assert_ne!(
            handoff["preflight"]["redacted_sha256"],
            handoff["preflight"]["original_sha256"]
        );
        assert!(!record.to_string().contains("fixture-credential"));
        assert_eq!(fs::read(&coordinator).unwrap(), coordinator_bytes);
    }

    #[test]
    fn report_terminal_record_closes_only_its_run() {
        use super::super::pipeline_driver::atomic_write;
        let fixture = TerminalFixture::committed_run();
        let receipt = fixture.scope.join("preflight.receipt.md");
        let coordinator = fixture.scope.join("coordinator.json");
        let documentation = fixture.scope.join("documentation-state.json");
        let retired = TerminalFixture::state_bytes("run-one");
        atomic_write(&coordinator, &retired).unwrap();

        let record = fixture.end_run("design-defect").unwrap();
        assert!(record["handoff"].is_null());
        assert_eq!(fixture.end_run("design-defect").unwrap(), record);
        assert!(fixture.end_run("goal-verified").is_err());

        assert_eq!(resolve_run(&fixture.common, &receipt), RunAssociation::None);
        assert!(associate_run(&fixture.common, &receipt, "run-one", "op-late").is_err());
        let begin_run = |run: &str, invocation: &str| {
            begin(
                &fixture.common,
                BeginInput {
                    phase: "pipeline".into(),
                    invocation_id: invocation.into(),
                    run_id: Some(run.into()),
                    worktree: fixture.root.clone(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: None,
                    plan_scope: Some("capture".into()),
                },
            )
        };
        assert!(begin_run("run-one", "retired").is_err());

        let changed =
            serde_json::to_vec(&json!({"accounting_run":{"run_id":"run-one"},"revision":9}))
                .unwrap();
        assert!(atomic_write(&coordinator, &changed).is_err());
        assert!(write_documentation_state(&documentation, b"{}", "run-one").is_err());
        assert!(recover_run_journal(&fixture.scope.join("projection-journal.json")).is_err());
        assert_eq!(fs::read(&coordinator).unwrap(), retired);
        assert!(!documentation.exists());

        let covers = |run| {
            refuse_closed_worktree(&fixture.common, &fixture.root, Some("capture"), run).is_err()
        };
        assert!(covers(Some("run-one")));
        assert!(!covers(Some("run-two")));
        assert!(!covers(None));
        let closures = archive_root(&fixture.common.canonicalize().unwrap()).join("closures");
        let finalize = closures.join(format!(
            "{}.json",
            digest_bytes(&archive_json(&json!([fixture.root, "run-one", "capture"])).unwrap())
        ));
        assert_eq!(fs::read_dir(&closures).unwrap().count(), 1);
        assert!(!finalize.exists());
        assert_eq!(
            closure_boundary_to_record(&fixture.common, &finalize, "pipeline-clean").unwrap(),
            "pipeline-clean"
        );

        // A new run takes the next generation while the old files are still in place.
        begin_run("run-two", "next").unwrap();
        associate_run(&fixture.common, &receipt, "run-two", "op-two").unwrap();
        assert_eq!(
            resolve_run(&fixture.common, &receipt),
            RunAssociation::Bound("run-two".into())
        );
        atomic_write(&coordinator, &TerminalFixture::state_bytes("run-two")).unwrap();
        EvidenceStore::open(&fixture.common)
            .unwrap()
            .publish(&event(
                "run-one",
                "op-late",
                "late-event",
                "gate",
                "gate-result",
                json!({"late":true}),
            ))
            .unwrap();
    }

    #[test]
    fn report_terminal_contention_refuses_without_deadlock() {
        let fixture = TerminalFixture::committed_run();
        let revision = fixture.scope.join(".coordinator-revision-lock");
        fs::create_dir(&revision).unwrap();
        let error = fixture.end_run("design-defect").unwrap_err().to_string();
        assert!(
            error.contains("coordinator revision lock unavailable"),
            "{error}"
        );
        assert!(!fixture.is_retired());
        fs::remove_dir(&revision).unwrap();

        let held = lock(&fixture.common).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (root, prompt) = (fixture.root.clone(), fixture.prompt.clone());
        let writer = std::thread::spawn(move || {
            let recorded = record_pipeline_terminal(&root, &prompt, "run-one", "design-defect");
            sender.send(recorded.is_ok()).unwrap();
        });
        assert!(receiver
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_err());
        drop(held);
        assert!(receiver
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap());
        writer.join().unwrap();
    }

    thread_local! {
        static ARCHIVE_WRITE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn run_archive_write_hook(path: &Path) {
        if let Some(hook) = ARCHIVE_WRITE_HOOK.with(|hook| hook.borrow_mut().take()) {
            hook(path);
        }
    }

    struct ZipFixture {
        _repo: tempfile::TempDir,
        root: PathBuf,
        common: PathBuf,
        base: String,
    }

    impl ZipFixture {
        const PLAN: &'static str = "# Zip\ncommitted plan body\n";

        fn committed_zip_fixture() -> Self {
            Self::with_init(&[])
        }

        fn with_init(options: &[&str]) -> Self {
            let repo = tempfile::tempdir().unwrap();
            let base_dir = repo.path().canonicalize().unwrap();
            let root = base_dir.join("main");
            fs::create_dir_all(&root).unwrap();
            let mut init = vec!["init", "-q", "-b", "main"];
            init.extend_from_slice(options);
            zip_git(&root, &init);
            zip_git(&root, &["config", "core.autocrlf", "false"]);
            fs::write(
                root.join(".gitignore"),
                ".dev/pipeline/\n.dev/reports/\n.dev/out/\n",
            )
            .unwrap();
            fs::create_dir_all(root.join(".dev/plans")).unwrap();
            fs::write(root.join(".dev/plans/zip.prompt.md"), Self::PLAN).unwrap();
            zip_git(&root, &["add", "-A"]);
            zip_git(&root, &["commit", "-q", "-m", "plan"]);
            let base = zip_git(&root, &["rev-parse", "HEAD"]);
            let common = super::super::usage::git_common_dir_in(&root)
                .unwrap()
                .canonicalize()
                .unwrap();
            Self {
                _repo: repo,
                root,
                common,
                base,
            }
        }

        fn publish_zip_record(&self, record: &EvidenceRecord) {
            EvidenceStore::open(&self.common)
                .unwrap()
                .publish(record)
                .unwrap();
        }

        /// Associates a run at `root` and records its plan and prompt version.
        fn start_zip_run(&self, root: &Path, run: &str, extra: Value) {
            let receipt = root.join(".dev/pipeline/zip/preflight.receipt.md");
            fs::create_dir_all(receipt.parent().unwrap()).unwrap();
            fs::write(&receipt, format!("run_id: {run}\n")).unwrap();
            associate_run(&self.common, &receipt, run, "op-0000000000000001").unwrap();
            let prompt = fs::read(root.join(".dev/plans/zip.prompt.md")).unwrap();
            let mut content = json!({"run_id":run,"git_base":self.base,
                "prompt_path":".dev/plans/zip.prompt.md","prompt_sha256":digest_bytes(&prompt)});
            if let (Some(content), Some(extra)) = (content.as_object_mut(), extra.as_object()) {
                content.extend(extra.clone());
            }
            self.publish_zip_record(&event(
                run,
                "op-0000000000000001",
                "run",
                "pipeline",
                "run",
                content,
            ));
        }

        fn record_zip_attempt(&self, run: &str, event_id: &str, attempt: &str, content: Value) {
            let mut record = event(
                run,
                "op-0000000000000002",
                event_id,
                "test",
                "gate-result",
                content,
            );
            record.task_id = Some(format!("T-{:02}", 1));
            record.attempt_id = Some(attempt.into());
            self.publish_zip_record(&record);
            std::thread::sleep(std::time::Duration::from_millis(3));
        }

        fn record_zip_usage(&self, run: &str, snapshot: &str, attempt: &str, cutoff: u64) {
            let mut observation = dispatch::usage::UsageObservation::new();
            observation.identity.attempt_id = Some(attempt.into());
            pipeline::usage::UsageStore::open(&self.common)
                .unwrap()
                .publish(&pipeline::usage::SnapshotEvidence {
                    schema_version: 1,
                    snapshot_id: snapshot.into(),
                    run_id: run.into(),
                    cutoff_unix_ms: cutoff,
                    observations: vec![pipeline::usage::ObservationRecord {
                        observation_id: snapshot.into(),
                        observation,
                    }],
                    intervals: vec![],
                })
                .unwrap();
        }

        fn end_zip_run(&self, root: &Path, run: &str) -> Value {
            record_pipeline_terminal(
                root,
                &root.join(".dev/plans/zip.prompt.md"),
                run,
                "design-defect",
            )
            .unwrap()
        }

        fn assemble_zip(&self, root: &Path, run: &str) -> Result<RunArchive, CaptureError> {
            assemble_run_archive(root, &ArchiveIdentity::Run(run.into()))
        }

        fn evidences(&self) -> Vec<String> {
            let Ok(listing) = fs::read_dir(self.root.join(".dev/reports/evidences")) else {
                return Vec::new();
            };
            let mut names: Vec<_> = listing
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    fn zip_git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn zip_entries(archive: &RunArchive) -> BTreeMap<String, String> {
        use std::io::Read;
        let mut reader = zip::ZipArchive::new(fs::File::open(&archive.path).unwrap()).unwrap();
        (0..reader.len())
            .map(|index| {
                let mut file = reader.by_index(index).unwrap();
                let name = file.name().unwrap().into_owned();
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                (name, text)
            })
            .collect()
    }

    fn zip_manifest(entries: &BTreeMap<String, String>) -> Value {
        serde_json::from_str(&entries["manifest.json"]).unwrap()
    }

    #[test]
    fn report_zip_keeps_both_attempts_in_order_with_missing_usage() {
        let fixture = ZipFixture::committed_zip_fixture();
        fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
        fixture.record_zip_attempt(
            "run-zip",
            "test-first",
            "test-1",
            json!({"outcome":"fail","exit_status":1,"output":"first test output"}),
        );
        fixture.record_zip_attempt(
            "run-zip",
            "test-second",
            "test-2",
            json!({"outcome":"pass","exit_status":0,"output":"second test output"}),
        );
        fixture.record_zip_usage("run-zip", "usage-second", "test-2", 1);
        fixture.end_zip_run(&fixture.root, "run-zip");

        let archive = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
        let entries = zip_entries(&archive);
        let summary = &entries["summary.md"];
        let first = summary.find("records/run-zip/test-first.json").unwrap();
        let second = summary.find("records/run-zip/test-second.json").unwrap();
        assert!(first < second, "{summary}");
        assert!(summary.contains("| test-1 | not provided |"), "{summary}");
        assert!(
            summary.contains("| test-2 | 1 observation(s) |"),
            "{summary}"
        );
        assert!(entries["records/run-zip/test-first.json"].contains("first test output"));
        assert!(entries["records/run-zip/test-second.json"].contains("second test output"));
        assert!(entries.contains_key("usage/evidence/usage-second.json"));
        assert!(entries.contains_key("records/run-zip/pipeline-terminal.json"));
        for link in summary.split("](").skip(1) {
            let target = link.split(')').next().unwrap();
            assert!(entries.contains_key(target), "{target}");
        }
        let verified =
            verify_run_archive(&fixture.root, &ArchiveIdentity::Run("run-zip".into())).unwrap();
        assert_eq!(verified.sha256, archive.sha256);
    }

    #[test]
    fn report_zip_stores_only_content_that_git_does_not_keep() {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        let scope = root.join(".dev/pipeline/zip");
        let output = root.join(".dev/out/shared.log");
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(&output, "unique shared output\n").unwrap();
        fs::write(root.join(".dev/out/unrelated.log"), "unrelated output\n").unwrap();
        let task_log = format!("T-{:02}/executor.log", 1);
        for (path, body) in [
            ("nested/.git/config", "nested checkout"),
            ("nested/file.txt", "nested checkout file"),
            ("cache/blob.txt", "cached bytes"),
            ("target/build.txt", "build bytes"),
            ("test-evidence/v1/index.json", "evidence index"),
            (task_log.as_str(), "executor log"),
            (".operation-custody", "lock node"),
        ] {
            let path = scope.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        let recorded = "# Zip\nembedded snapshot that no commit holds\n";
        fixture.start_zip_run(
            root,
            "run-zip",
            json!({"source_path":".dev/plans/zip.prompt.md",
                "source_sha256":digest_bytes(recorded.as_bytes()),"source_snapshot":recorded}),
        );
        for id in ["first-output", "second-output"] {
            fixture.record_zip_attempt("run-zip", id, id, json!({"stdout_path":output}));
        }
        zip_git(root, &["checkout", "-q", "-b", "topic"]);
        fs::write(root.join("code.txt"), "merged code\n").unwrap();
        zip_git(root, &["add", "code.txt"]);
        zip_git(root, &["commit", "-q", "-m", "code"]);
        zip_git(root, &["checkout", "-q", "main"]);
        zip_git(root, &["merge", "-q", "topic"]);
        fixture.end_zip_run(root, "run-zip");

        let entries = zip_entries(&fixture.assemble_zip(root, "run-zip").unwrap());
        let manifest = zip_manifest(&entries);
        assert!(manifest["code"]["final_reachable_from"].is_string());
        assert!(!entries.contains_key("git/changes.diff"));
        let all = entries.values().cloned().collect::<Vec<_>>().join("\n");
        for absent in [
            "committed plan body",
            "merged code",
            "nested checkout",
            "cached bytes",
            "build bytes",
            "evidence index",
            "lock node",
            "unrelated output",
        ] {
            assert!(!all.contains(absent), "{absent}");
        }
        let holding = |text: &str| {
            entries
                .iter()
                .filter(|(name, body)| *name != "manifest.json" && body.contains(text))
                .count()
        };
        assert!(!entries["manifest.json"].contains("recipe"));
        assert_eq!(holding("unique shared output"), 1);
        assert_eq!(holding("executor log"), 1);
        assert_eq!(holding("embedded snapshot that no commit holds"), 1);
        let versions = manifest["versions"].as_array().unwrap();
        let committed = digest_bytes(ZipFixture::PLAN.as_bytes());
        let reference = versions
            .iter()
            .find(|version| version["sha256"] == committed.as_str())
            .unwrap();
        assert!(reference["commit"].is_string() && reference["blob"].is_string());
        assert!(reference.get("stored").is_none());
    }

    #[test]
    fn report_zip_keeps_bodies_and_diff_of_an_unreachable_run() {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        zip_git(root, &["checkout", "-q", "-b", "topic"]);
        fs::write(
            root.join(".dev/plans/zip.prompt.md"),
            "# Zip\nbranch only prompt\n",
        )
        .unwrap();
        fs::write(root.join("code.txt"), "branch only code\n").unwrap();
        zip_git(root, &["add", "-A"]);
        zip_git(root, &["commit", "-q", "-m", "branch"]);
        fixture.start_zip_run(root, "run-zip", json!({}));
        zip_git(root, &["checkout", "-q", "--detach"]);
        zip_git(root, &["branch", "-q", "-D", "topic"]);
        fixture.end_zip_run(root, "run-zip");

        let entries = zip_entries(&fixture.assemble_zip(root, "run-zip").unwrap());
        let manifest = zip_manifest(&entries);
        assert!(manifest["code"]["final_reachable_from"].is_null());
        assert!(entries["git/changes.diff"].contains("+branch only code"));
        let stored = manifest["versions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|version| version["stored"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(stored.len(), 1, "{manifest}");
        assert!(entries[stored[0]].contains("branch only prompt"));
    }

    #[test]
    fn report_zip_keeps_the_code_of_a_run_whose_branch_still_exists() {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        zip_git(root, &["checkout", "-q", "-b", "topic"]);
        fs::write(
            root.join(".dev/plans/zip.prompt.md"),
            "# Zip\nbranch only prompt\n",
        )
        .unwrap();
        fs::write(root.join("code.txt"), "branch only code\n").unwrap();
        zip_git(root, &["add", "-A"]);
        zip_git(root, &["commit", "-q", "-m", "branch"]);
        fixture.start_zip_run(root, "run-zip", json!({}));
        fixture.end_zip_run(root, "run-zip");

        // The run's own branch is still there, yet it can disappear after the archive.
        let entries = zip_entries(&fixture.assemble_zip(root, "run-zip").unwrap());
        let manifest = zip_manifest(&entries);
        assert!(
            manifest["code"]["final_reachable_from"].is_null(),
            "{manifest}"
        );
        assert!(entries["git/changes.diff"].contains("+branch only code"));
        let stored = manifest["versions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|version| version["stored"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(stored.len(), 1, "{manifest}");
        assert!(entries[stored[0]].contains("branch only prompt"));

        // A tag keeps the commit, so the archive then holds a reference only.
        let tagged = ZipFixture::committed_zip_fixture();
        zip_git(&tagged.root, &["checkout", "-q", "-b", "topic"]);
        fs::write(tagged.root.join("code.txt"), "tagged code\n").unwrap();
        zip_git(&tagged.root, &["add", "-A"]);
        zip_git(&tagged.root, &["commit", "-q", "-m", "tagged"]);
        zip_git(&tagged.root, &["tag", "kept"]);
        tagged.start_zip_run(&tagged.root, "run-zip", json!({}));
        tagged.end_zip_run(&tagged.root, "run-zip");
        let entries = zip_entries(&tagged.assemble_zip(&tagged.root, "run-zip").unwrap());
        let manifest = zip_manifest(&entries);
        assert_eq!(manifest["code"]["final_reachable_from"], "refs/tags/kept");
        assert!(!entries.contains_key("git/changes.diff"));
    }

    #[test]
    fn report_zip_lands_in_the_verified_primary_checkout() {
        let named = |archive: &RunArchive, end: &Value| {
            let time = super::super::test_engine::utc_rfc3339(
                UNIX_EPOCH + std::time::Duration::from_millis(end["end_unix_ms"].as_u64().unwrap()),
            )
            .replace(['-', ':', '.'], "");
            assert_eq!(time.len(), "20261118T084530123Z".len());
            assert_eq!(
                archive.path.file_name().unwrap().to_string_lossy(),
                format!("{time}__zip__run-zip.zip")
            );
        };
        let normal = ZipFixture::committed_zip_fixture();
        normal.start_zip_run(&normal.root, "run-zip", json!({}));
        let end = normal.end_zip_run(&normal.root, "run-zip");
        let archive = normal.assemble_zip(&normal.root, "run-zip").unwrap();
        assert_eq!(
            archive.path.parent().unwrap(),
            normal.root.join(".dev/reports/evidences")
        );
        named(&archive, &end);

        let linked = ZipFixture::committed_zip_fixture();
        let worktree = linked.root.parent().unwrap().join("linked");
        zip_git(
            &linked.root,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                comparable_path(&worktree).to_str().unwrap(),
            ],
        );
        let worktree = worktree.canonicalize().unwrap();
        linked.start_zip_run(&worktree, "run-zip", json!({}));
        let end = linked.end_zip_run(&worktree, "run-zip");
        let archive = linked.assemble_zip(&worktree, "run-zip").unwrap();
        assert_eq!(
            archive.path.parent().unwrap(),
            linked.root.join(".dev/reports/evidences")
        );
        named(&archive, &end);
        assert!(!worktree.join(".dev/reports").exists());

        let data = tempfile::tempdir().unwrap();
        let separate = data.path().join("data.git");
        let option = format!(
            "--separate-git-dir={}",
            comparable_path(&separate).display()
        );
        let moved = ZipFixture::with_init(&[&option]);
        moved.start_zip_run(&moved.root, "run-zip", json!({}));
        moved.end_zip_run(&moved.root, "run-zip");
        let archive = moved.assemble_zip(&moved.root, "run-zip").unwrap();
        assert_eq!(
            archive.path.parent().unwrap(),
            moved.root.join(".dev/reports/evidences")
        );

        let worktree = moved.root.parent().unwrap().join("linked");
        zip_git(
            &moved.root,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                comparable_path(&worktree).to_str().unwrap(),
            ],
        );
        let worktree = worktree.canonicalize().unwrap();
        moved.start_zip_run(&worktree, "run-linked", json!({}));
        moved.end_zip_run(&worktree, "run-linked");
        let receipt = worktree.join(".dev/pipeline/zip/preflight.receipt.md");
        let before = fs::read(&receipt).unwrap();
        let error = moved
            .assemble_zip(&worktree, "run-linked")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("primary checkout path is unverified"),
            "{error}"
        );
        assert_eq!(fs::read(&receipt).unwrap(), before);
        assert!(!worktree.join(".dev/reports").exists());
    }

    #[test]
    fn report_zip_refuses_missing_and_non_text_sources() {
        for (setup, why) in [
            ("missing", "uncovered registered source"),
            ("binary", "non-text archive source"),
        ] {
            let fixture = ZipFixture::committed_zip_fixture();
            fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
            let output = fixture.root.join(".dev/pipeline/zip/output.log");
            if setup == "missing" {
                fixture.record_zip_attempt(
                    "run-zip",
                    "output",
                    "test-1",
                    json!({"stdout_path":output}),
                );
            } else {
                fs::write(&output, [0xff, 0xfe, 0x00]).unwrap();
            }
            fixture.end_zip_run(&fixture.root, "run-zip");
            let error = fixture
                .assemble_zip(&fixture.root, "run-zip")
                .unwrap_err()
                .to_string();
            assert!(error.contains(why), "{setup}: {error}");
            assert!(fixture.evidences().is_empty());
            assert_eq!(output.exists(), setup == "binary");
        }
    }

    #[test]
    fn report_zip_failures_keep_sources_and_retry_identically() {
        let fixture = ZipFixture::committed_zip_fixture();
        fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
        let output = fixture.root.join(".dev/pipeline/zip/output.log");
        fs::write(&output, "kept output\n").unwrap();
        fixture.end_zip_run(&fixture.root, "run-zip");
        let reports = fixture.root.join(".dev/reports");

        fs::write(&reports, "not a directory").unwrap();
        assert!(fixture.assemble_zip(&fixture.root, "run-zip").is_err());
        fs::remove_file(&reports).unwrap();

        ARCHIVE_WRITE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path: &Path| {
                fs::write(path, "corrupted").unwrap();
            }));
        });
        let error = fixture
            .assemble_zip(&fixture.root, "run-zip")
            .unwrap_err()
            .to_string();
        assert!(error.contains("read-back differs"), "{error}");
        assert!(fixture.evidences().is_empty());

        fs::write(&output, "changed output\n").unwrap();
        let error = fixture
            .assemble_zip(&fixture.root, "run-zip")
            .unwrap_err()
            .to_string();
        assert!(error.contains("changed after selection"), "{error}");
        fs::remove_file(&output).unwrap();
        let error = fixture
            .assemble_zip(&fixture.root, "run-zip")
            .unwrap_err()
            .to_string();
        assert!(error.contains("missing required source"), "{error}");
        assert!(fixture.evidences().is_empty());
        fs::write(&output, "kept output\n").unwrap();

        let first = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
        let name = fixture.evidences();
        assert_eq!(name.len(), 1);
        let bytes = fs::read(&first.path).unwrap();
        let again = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
        assert_eq!((&again.path, &again.sha256), (&first.path, &first.sha256));
        fs::remove_file(&first.path).unwrap();
        let rebuilt = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
        assert_eq!(rebuilt.path, first.path);
        assert_eq!(fs::read(&rebuilt.path).unwrap(), bytes);

        fs::write(&first.path, "another archive").unwrap();
        let error = fixture
            .assemble_zip(&fixture.root, "run-zip")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("a different archive already has the name"),
            "{error}"
        );
        assert_eq!(fs::read(&first.path).unwrap(), b"another archive");
        assert_eq!(fixture.evidences(), name);
        assert!(
            verify_run_archive(&fixture.root, &ArchiveIdentity::Run("run-zip".into())).is_err()
        );
        assert_eq!(fs::read(&output).unwrap(), b"kept output\n");
    }

    #[test]
    fn report_zip_metrics_match_direct_calls_and_survive_late_usage() {
        use pipeline::report::metrics;
        let fixture = ZipFixture::committed_zip_fixture();
        fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
        fixture.record_zip_attempt("run-zip", "test-first", "test-1", json!({"outcome":"fail"}));
        fixture.record_zip_usage("run-zip", "usage-first", "test-1", 1);
        let end = fixture.end_zip_run(&fixture.root, "run-zip");
        let cutoff = end["cutoff_unix_ms"].as_u64().unwrap();
        let archive = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
        let entries = zip_entries(&archive);

        let frozen =
            pipeline::report::freeze_inputs_at(&fixture.common, "run-zip", cutoff).unwrap();
        let input = MetricInput::from_frozen(&frozen).unwrap();
        let roster = pipeline::report::evidence::embedded_roster();
        let direct = [
            (
                "state-consistency",
                format!("{:#?}\n", metrics::state_consistency(&input, "actual")),
            ),
            (
                "receipt-rejection",
                format!("{:#?}\n", metrics::receipt_rejection(&input, "actual")),
            ),
            (
                "security",
                format!("{:#?}\n", metrics::security(&input, "actual").unwrap()),
            ),
            (
                "correctness",
                format!("{:#?}\n", metrics::correctness(&input, "actual").unwrap()),
            ),
            (
                "cost-efficiency",
                format!(
                    "{:#?}\n",
                    metrics::cost_efficiency(&input, "actual").unwrap()
                ),
            ),
            (
                "failure-recovery",
                format!(
                    "{:#?}\n",
                    metrics::failure_recovery(&input, "actual").unwrap()
                ),
            ),
            (
                "correction-effectiveness",
                format!(
                    "{:#?}\n",
                    metrics::correction_effectiveness(&input, "actual", CorrectionScope::Run)
                        .unwrap()
                ),
            ),
            (
                "design-effectiveness",
                format!(
                    "{:#?}\n",
                    pipeline::report::design::design_effectiveness(&input, "actual", roster)
                        .unwrap()
                ),
            ),
        ];
        for (name, expected) in direct {
            assert_eq!(entries[&format!("metrics/{name}.txt")], expected, "{name}");
        }

        fixture.record_zip_usage("run-zip", "usage-late", "test-1", cutoff + 10);
        fs::remove_file(&archive.path).unwrap();
        let retried = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
        assert_eq!(retried.sha256, archive.sha256);
    }

    #[test]
    fn report_zip_marks_an_entry_archive_without_inventing_a_run() {
        let fixture = ZipFixture::committed_zip_fixture();
        let prompt = fixture.root.join(".dev/plans/zip.prompt.md");
        let refused = PipelineObservation::start(&fixture.root, &prompt, json!({}))
            .unwrap()
            .finish_entry(
                gal_engine::ExitCode::Error,
                json!({}),
                EntryNote {
                    kind: "preflight",
                    prompt_sha256: digest_bytes(ZipFixture::PLAN.as_bytes()),
                    root: None,
                    evidence: json!({"reason":"observed refusal"}),
                },
            )
            .unwrap();
        let scope = entry_id(&refused).unwrap();
        let ended = now();
        let mut terminal = event(
            &scope,
            &refused,
            TERMINAL_EVENT,
            "pipeline",
            TERMINAL_EVENT,
            json!({"plan_scope":"zip","source_worktree":fixture.root,"outcome":"refused",
                "end_unix_ms":ended,"cutoff_unix_ms":ended}),
        );
        terminal.recorded_at_unix_ms = ended;
        fixture.publish_zip_record(&terminal);

        let identity = ArchiveIdentity::Entry(refused.clone());
        let archive = assemble_run_archive(&fixture.root, &identity).unwrap();
        assert!(archive
            .path
            .to_string_lossy()
            .ends_with(&format!("__zip__{refused}.zip")));
        let entries = zip_entries(&archive);
        let manifest = zip_manifest(&entries);
        assert_eq!(manifest["identity"]["kind"], "entry");
        assert!(manifest["metrics"]["not_applicable"].is_string());
        assert!(manifest["code"]["not_applicable"].is_string());
        assert!(!entries.keys().any(|name| name.starts_with("metrics/")));
        assert!(entries
            .values()
            .any(|body| body.contains("observed refusal")));
        assert!(!fixture.common.join("gal/usage/v1").exists());
        verify_run_archive(&fixture.root, &identity).unwrap();
    }

    /// Writes files below the `zip` run scope and returns the scope directory.
    fn write_cleanup_files(fixture: &ZipFixture, files: &[(&str, &str)]) -> PathBuf {
        let scope = fixture.root.join(".dev/pipeline/zip");
        for (name, body) in files {
            let path = scope.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        scope
    }

    /// Every saved record, usage file and archive record of the repository.
    fn saved_cleanup_state(common: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut pending = vec![common.join("gal")];
        let mut state = BTreeMap::new();
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if !path.to_string_lossy().ends_with("lock") {
                    state.insert(path.clone(), fs::read(path).unwrap());
                }
            }
        }
        state
    }

    fn cleanup_names(paths: &[PathBuf]) -> Vec<String> {
        let mut names: Vec<_> = paths
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Makes the removal of one file fail until the returned release runs.
    fn pin_cleanup_file(path: &Path) -> Box<dyn FnOnce()> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Shares read and write access but not delete access.
            let held = fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(path)
                .unwrap();
            Box::new(move || drop(held))
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let parent = path.parent().unwrap().to_path_buf();
            let mode = |bits| fs::Permissions::from_mode(bits);
            fs::set_permissions(&parent, mode(0o555)).unwrap();
            Box::new(move || fs::set_permissions(&parent, mode(0o755)).unwrap())
        }
    }

    #[test]
    fn report_cleanup_removes_unchanged_members_and_finishes_on_retry() {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        fixture.start_zip_run(root, "run-zip", json!({}));
        let scope = write_cleanup_files(
            &fixture,
            &[
                ("task-a/executor.log", "executor log"),
                ("pinned/output.log", "pinned output"),
                ("changed.log", "archived text"),
            ],
        );
        fs::create_dir(scope.join(".operation-custody")).unwrap();
        fs::create_dir(scope.join(".coordinator-revision-lock")).unwrap();
        let external = root.join(".dev/out/shared.log");
        fs::create_dir_all(external.parent().unwrap()).unwrap();
        fs::write(&external, "external output").unwrap();
        fixture.record_zip_attempt(
            "run-zip",
            "external-output",
            "test-1",
            json!({"stdout_path":external}),
        );
        fs::remove_dir(scope.join(".coordinator-revision-lock")).unwrap();
        fixture.end_zip_run(root, "run-zip");
        fs::create_dir(scope.join(".coordinator-revision-lock")).unwrap();
        let archive = fixture.assemble_zip(root, "run-zip").unwrap();
        let zip = fs::read(&archive.path).unwrap();
        let saved = saved_cleanup_state(&fixture.common);
        let identity = ArchiveIdentity::Run("run-zip".into());

        fs::write(scope.join("changed.log"), "changed text").unwrap();
        let release = pin_cleanup_file(&scope.join("pinned/output.log"));
        let first = clean_archived_run(root, &identity).unwrap();
        assert_eq!(
            cleanup_names(&first.removed),
            ["executor.log", "preflight.receipt.md"]
        );
        let report = first.incomplete.join("\n");
        assert_eq!(first.incomplete.len(), 2, "{report}");
        assert!(
            report.contains("changed.log: the content changed"),
            "{report}"
        );
        assert!(report.contains("pinned/output.log: "), "{report}");
        assert!(scope.join("pinned/output.log").exists());
        assert!(!scope.join("task-a").exists());
        release();

        fs::write(scope.join("changed.log"), "archived text").unwrap();
        let second = clean_archived_run(root, &identity).unwrap();
        assert_eq!(
            cleanup_names(&second.removed),
            ["changed.log", "output.log"]
        );
        assert!(second.incomplete.is_empty(), "{:?}", second.incomplete);
        let third = clean_archived_run(root, &identity).unwrap();
        assert!(third.removed.is_empty() && third.incomplete.is_empty());

        assert!(!scope.join("pinned").exists());
        assert!(scope.join(".operation-custody").is_dir());
        assert!(scope.join(".coordinator-revision-lock").is_dir());
        assert_eq!(fs::read(&external).unwrap(), b"external output");
        assert_eq!(
            fs::read_to_string(root.join(".dev/plans/zip.prompt.md")).unwrap(),
            ZipFixture::PLAN
        );
        assert_eq!(fs::read(&archive.path).unwrap(), zip);
        assert_eq!(saved_cleanup_state(&fixture.common), saved);
        verify_run_archive(root, &identity).unwrap();
    }

    #[test]
    fn report_cleanup_keeps_what_a_newer_run_of_the_scope_owns() {
        use gal_foundation::platform::create_dir_link;
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        fixture.start_zip_run(root, "run-zip", json!({}));
        let scope = write_cleanup_files(
            &fixture,
            &[("old.log", "old output"), ("same.log", "same bytes")],
        );
        let external = tempfile::tempdir().unwrap();
        fs::write(external.path().join("sentinel.txt"), "sentinel").unwrap();
        fs::create_dir_all(scope.join("task-a/red-proof")).unwrap();
        let link = scope.join("task-a/red-proof/external");
        create_dir_link(external.path(), &link).unwrap();
        fixture.end_zip_run(root, "run-zip");
        let archive = fixture.assemble_zip(root, "run-zip").unwrap();
        let zip = fs::read(&archive.path).unwrap();

        // The next generation starts later than the margin and reuses two paths.
        std::thread::sleep(std::time::Duration::from_millis(300));
        fixture.start_zip_run(root, "run-next", json!({}));
        write_cleanup_files(
            &fixture,
            &[("same.log", "same bytes"), ("new.log", "new output")],
        );
        let saved = saved_cleanup_state(&fixture.common);

        let identity = ArchiveIdentity::Run("run-zip".into());
        let cleanup = clean_archived_run(root, &identity).unwrap();
        assert_eq!(cleanup_names(&cleanup.removed), ["old.log"]);
        let report = cleanup.incomplete.join("\n");
        assert_eq!(cleanup.incomplete.len(), 3, "{report}");
        for kept in [
            "same.log: a newer run may have reused",
            "preflight.receipt.md: a newer run may have reused",
            "external: link node of a shared scope",
        ] {
            assert!(report.contains(kept), "{kept}: {report}");
        }
        assert_eq!(fs::read(scope.join("new.log")).unwrap(), b"new output");
        assert_eq!(
            fs::read(scope.join("preflight.receipt.md")).unwrap(),
            b"run_id: run-next\n"
        );
        assert!(link.join("sentinel.txt").exists());
        assert_eq!(saved_cleanup_state(&fixture.common), saved);
        assert_eq!(fs::read(&archive.path).unwrap(), zip);
        let receipt = scope.join("preflight.receipt.md");
        assert!(lookup_run_generation(&fixture.common, &receipt, "run-next")
            .unwrap()
            .is_some());
    }

    #[test]
    fn report_cleanup_removes_link_nodes_without_opening_their_targets() {
        use gal_foundation::platform::create_dir_link;
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        fixture.start_zip_run(root, "run-zip", json!({}));
        let scope = write_cleanup_files(&fixture, &[("swapped", "archived file")]);
        let external = tempfile::tempdir().unwrap();
        fs::write(external.path().join("sentinel.txt"), "sentinel").unwrap();
        fs::create_dir_all(scope.join("task-a/red-proof")).unwrap();
        create_dir_link(external.path(), &scope.join("task-a/red-proof/external")).unwrap();
        fixture.end_zip_run(root, "run-zip");
        fixture.assemble_zip(root, "run-zip").unwrap();
        fs::remove_file(scope.join("swapped")).unwrap();
        create_dir_link(external.path(), &scope.join("swapped")).unwrap();

        let cleanup = clean_archived_run(root, &ArchiveIdentity::Run("run-zip".into())).unwrap();
        assert_eq!(
            cleanup_names(&cleanup.removed),
            ["external", "preflight.receipt.md"]
        );
        let report = cleanup.incomplete.join("\n");
        assert_eq!(cleanup.incomplete.len(), 1, "{report}");
        assert!(report.contains("swapped"), "{report}");
        assert!(fs::symlink_metadata(scope.join("swapped")).is_ok());
        assert!(!scope.join("task-a").exists());
        assert_eq!(
            fs::read(external.path().join("sentinel.txt")).unwrap(),
            b"sentinel"
        );
    }

    #[test]
    fn report_archive_reads_no_pointer_from_captured_process_output() {
        let log = "test-runs/run-1/stages/00-00-metadata/stdout.log";
        for (name, captured) in [(log, true), ("evidence.json", false)] {
            let fixture = ZipFixture::committed_zip_fixture();
            let root = &fixture.root;
            fixture.start_zip_run(root, "run-zip", json!({}));
            let gone = root.join("gal-selection-base-gone/Cargo.toml");
            let body = json!({"packages":[{"manifest_path":gone}]}).to_string();
            write_cleanup_files(&fixture, &[(name, &body)]);
            fixture.end_zip_run(root, "run-zip");
            let archive = fixture.assemble_zip(root, "run-zip");
            if captured {
                // The log is archived as a file and registers no pointer.
                archive.unwrap();
            } else {
                // The same text in an evidence file is a registered pointer to a missing file.
                let error = archive.unwrap_err().to_string();
                assert!(error.contains("uncovered registered source"), "{error}");
            }
        }
    }

    #[test]
    fn report_cleanup_refuses_writers_and_unverified_archives_without_removing() {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        fixture.start_zip_run(root, "run-zip", json!({}));
        let scope = write_cleanup_files(&fixture, &[("output.log", "kept output")]);
        fixture.end_zip_run(root, "run-zip");
        let identity = ArchiveIdentity::Run("run-zip".into());
        let rejected = |identity: &ArchiveIdentity, reason: &str| {
            let error = clean_archived_run(root, identity).unwrap_err().to_string();
            assert!(error.contains(reason), "{reason}: {error}");
            assert!(scope.join("output.log").exists());
            assert!(scope.join("preflight.receipt.md").exists());
        };
        rejected(&identity, "no saved archive selection");
        let archive = fixture.assemble_zip(root, "run-zip").unwrap();
        let zip = fs::read(&archive.path).unwrap();

        rejected(
            &ArchiveIdentity::Run("run-other".into()),
            "no terminal record",
        );
        fs::remove_file(&archive.path).unwrap();
        rejected(&identity, "archive unavailable");
        fs::write(&archive.path, "another archive").unwrap();
        rejected(&identity, "ZIP read");
        fs::write(&archive.path, &zip).unwrap();

        let held = archive_operation_lock(&fixture.common).unwrap();
        rejected(&identity, "active operation writer");
        drop(held);

        let operation = "op-00000000000000aa";
        let writer = |kind: &str| {
            fixture.publish_zip_record(&event(
                "run-zip",
                operation,
                &format!("{operation}-{kind}"),
                "finalize",
                &format!("operation-{kind}"),
                json!({}),
            ));
        };
        writer("begin");
        rejected(&identity, "active writer");
        writer("end");
        let cleanup = clean_archived_run(root, &identity).unwrap();
        assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
        assert!(!scope.join("output.log").exists());
    }

    #[test]
    fn report_cleanup_of_an_entry_removes_only_its_registered_outputs() {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        let scope = write_cleanup_files(
            &fixture,
            &[
                ("refusal.log", "observed output"),
                ("unowned.log", "unowned output"),
            ],
        );
        let prompt = root.join(".dev/plans/zip.prompt.md");
        let refused = PipelineObservation::start(root, &prompt, json!({}))
            .unwrap()
            .finish_entry(
                gal_engine::ExitCode::Error,
                json!({}),
                EntryNote {
                    kind: "preflight",
                    prompt_sha256: digest_bytes(ZipFixture::PLAN.as_bytes()),
                    root: None,
                    evidence: json!({"stdout_path":scope.join("refusal.log")}),
                },
            )
            .unwrap();
        let ended = now();
        let mut terminal = event(
            &entry_id(&refused).unwrap(),
            &refused,
            TERMINAL_EVENT,
            "pipeline",
            TERMINAL_EVENT,
            json!({"plan_scope":"zip","source_worktree":root,"outcome":"refused",
                "end_unix_ms":ended,"cutoff_unix_ms":ended}),
        );
        terminal.recorded_at_unix_ms = ended;
        fixture.publish_zip_record(&terminal);
        let identity = ArchiveIdentity::Entry(refused);
        assemble_run_archive(root, &identity).unwrap();

        let cleanup = clean_archived_run(root, &identity).unwrap();
        assert_eq!(cleanup_names(&cleanup.removed), ["refusal.log"]);
        assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
        assert!(scope.join("unowned.log").exists());
    }
}
