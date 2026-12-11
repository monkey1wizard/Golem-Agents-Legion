use super::*;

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

pub(super) fn compare_receipt_value(expected: Value, observed: Value, reason: &str) -> Value {
    if expected.is_null() || observed.is_null() {
        json!({"status":"unknown", "expected":expected, "observed":observed, "reason":reason})
    } else {
        json!({"status":if expected == observed { "pass" } else { "fail" },
            "expected":expected, "observed":observed})
    }
}

pub(super) fn receipt_freshness(text: &str, expected: &Value, actual: &Value) -> Value {
    let field = |name| receipt_field(text, name).ok().flatten().map(str::to_owned);
    let worktree_root = pipeline::support::worktree_root::current_worktree_root()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    let worktree = worktree_root
        .as_ref()
        .map(|path| crate::commands::pipeline_execution::binding_path_text(path));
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

pub(super) fn envelope_value(envelope: &pipeline::receipt::ReceiptEnvelope) -> Value {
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
        let common_dir = pipeline::support::git_dir::git_common_dir_in(&worktree);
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
        if let Ok(expected) = crate::commands::report_capture::receipt_envelope(Some(scope), None) {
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
        match pipeline::receipt::parse_receipt_envelope(text) {
            Ok(actual) => {
                self.actual = envelope_value(&actual);
                self.parse_result = json!({"status":"pass"});
            }
            Err(error) => self.parse_result = json!({"status":"fail", "error":error}),
        }
        self.freshness = receipt_freshness(text, &self.expected_envelope, &self.actual);
    }

    /// Verifies `text` against `expected` and records the result. A removed coordinator refuses
    /// a success handoff that a newer generation verified.
    pub(crate) fn verify(
        &mut self,
        text: &str,
        expected: &pipeline::receipt::ReceiptEnvelope,
    ) -> Result<(), String> {
        self.verify_by(text, expected, Rebind::Refuse)
    }

    /// [`Self::verify`] for a finalize receipt, which accepts a verified rebind.
    pub(crate) fn verify_for_finalize(
        &mut self,
        text: &str,
        expected: &pipeline::receipt::ReceiptEnvelope,
    ) -> Result<(), String> {
        self.verify_by(text, expected, Rebind::Accept)
    }

    fn verify_by(
        &mut self,
        text: &str,
        expected: &pipeline::receipt::ReceiptEnvelope,
        policy: Rebind,
    ) -> Result<(), String> {
        self.expected_envelope = envelope_value(expected);
        self.freshness = receipt_freshness(text, &self.expected_envelope, &self.actual);
        let result = verify_receipt_envelope_by(text, expected, policy);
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
