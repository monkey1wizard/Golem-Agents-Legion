//! Runs one regression operation and records it. The operation is a contained child process or
//! a body in this process, and its claim, output and result go below the plan scope directory.

mod budget;

pub use budget::*;

use crate::operation_record::*;
use pipeline::support::receipt_path::validate_task_component;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The coordinator attempt that owns an operation. The crate above this one implements it, so
/// an operation can name its driver without reading the run state of a pipeline.
pub trait OperationDriver {
    /// The attempt that the claim of the operation names.
    fn driver_attempt(&self) -> &pipeline::coordinator::ActiveAttempt;
    /// The coordinator revision that the claim of the operation names.
    fn coordinator_revision(&self) -> u64;
    /// Takes the terminal record of a finished operation. The driver writes it when it closes,
    /// because the record must carry the closing revision.
    fn defer_terminal(&mut self, attempt_dir: PathBuf, terminal: serde_json::Value);
}

/// The error text of a not-started outcome whose deadline passed before the child launched.
pub const UNIT_PRELAUNCH_DEADLINE_ERROR: &str = "deadline expired before launch";

/// Outcome of one regression operation, kept whether or not it succeeded.
pub struct RegressionRun {
    pub attempt_dir: PathBuf,
    pub succeeded: bool,
    pub outcome: serde_json::Value,
    pub outcome_text: String,
}

/// Stop and cleanup budgets of one regression operation, in milliseconds from its start.
#[derive(Clone, Copy)]
pub struct RegressionLimits {
    pub stop_ms: u64,
    pub deadline_ms: u64,
}

impl RegressionLimits {
    pub fn regression_default_limits() -> Self {
        Self {
            stop_ms: REGRESSION_STOP_MS,
            deadline_ms: REGRESSION_DEADLINE_MS,
        }
    }
}

/// Runs one operation under `scope_root`, the plan scope directory that holds
/// `<task>/operations/<key>/<attempt>`, and returns its recorded outcome.
pub fn execute_regression_in_scope(
    scope_root: &Path,
    task: &str,
    binding: serde_json::Value,
    cwd: &Path,
    argv: &[String],
    bounded: Option<(
        &Path,
        &str,
        &[(std::ffi::OsString, std::ffi::OsString)],
        bool,
    )>,
    expected_case: Option<(&str, bool)>,
    driver: Option<&mut dyn OperationDriver>,
    recovery: Option<&RecoverySuccessor>,
    limits: RegressionLimits,
) -> Result<RegressionRun, String> {
    execute_operation_core(
        scope_root,
        task,
        binding,
        cwd,
        argv,
        bounded,
        expected_case,
        driver,
        recovery,
        limits,
        None,
    )
}

/// An operation body that runs in this process. It writes its own output to the two files and
/// returns its exit code. The current process is the operation owner.
pub type InProcessRun<'a> =
    &'a mut dyn FnMut(&std::fs::File, &std::fs::File) -> Result<i32, String>;

pub fn execute_operation_core(
    scope_root: &Path,
    task: &str,
    binding: serde_json::Value,
    cwd: &Path,
    argv: &[String],
    bounded: Option<(
        &Path,
        &str,
        &[(std::ffi::OsString, std::ffi::OsString)],
        bool,
    )>,
    expected_case: Option<(&str, bool)>,
    mut driver: Option<&mut dyn OperationDriver>,
    recovery: Option<&RecoverySuccessor>,
    limits: RegressionLimits,
    mut in_process: Option<InProcessRun>,
) -> Result<RegressionRun, String> {
    let started = Instant::now();
    let key = operation_key(&binding)?;
    validate_task_component(task)?;
    let operation_dir = scope_root.join(task).join("operations").join(&key);
    let validated = operation_validated_attempts(
        &operation_dir,
        &key,
        &binding,
        true,
        recovery.map(|identity| identity.predecessor_attempt_id.as_str()),
    )?;
    if let Some(path) = validated.into_iter().next() {
        println!("REGRESSION: {} result reused", argv.join(" "));
        return Ok(RegressionRun {
            attempt_dir: path,
            succeeded: true,
            outcome: serde_json::json!({"kind":"exited","code":0}),
            outcome_text: "reused".into(),
        });
    }
    static NEXT_OUTPUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = NEXT_OUTPUT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let attempt = recovery
        .map(|identity| identity.attempt_id.clone())
        .unwrap_or_else(|| format!("{}-{stamp}-{sequence}", std::process::id()));
    validate_task_component(&attempt)?;
    let attempt_dir = operation_dir.join(&attempt);
    if recovery.is_some() {
        std::fs::create_dir(&attempt_dir).map_err(|e| e.to_string())?;
    }
    let lineage = recovery
        .map(|identity| identity.original_lineage_id.as_str())
        .unwrap_or(&attempt);
    let predecessor = recovery.map(|identity| identity.predecessor_attempt_id.as_str());
    let mut common = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":attempt,"original_lineage_id":lineage,"predecessor_attempt_id":predecessor});
    common["owner"] = serde_json::json!({"pid":std::process::id(),"process_birth":dispatch::dispatch::process_birth_identity(std::process::id())});
    common["driver_attempt"] = serde_json::json!(driver.as_ref().map(|d| d.driver_attempt()));
    common["coordinator_revision"] =
        serde_json::json!(driver.as_ref().map(|d| d.coordinator_revision()));
    let claim = build_operation_claim(&common)?;
    use std::io::Write;
    let mut claim_file = operation_create_file(&attempt_dir, "claim.json")?;
    #[cfg(any(test, feature = "test-support"))]
    if recovery.is_some() && RECOVERY_CLAIM_WRITE_FAILURE.with(|fault| fault.get()) {
        claim_file =
            std::fs::File::open(attempt_dir.join("claim.json")).map_err(|e| e.to_string())?;
    }
    claim_file
        .write_all(&claim)
        .and_then(|_| claim_file.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(any(test, feature = "test-support"))]
    if recovery.is_some() {
        recovery_stage("attempt claim saved")?;
    }
    let claim_hash = operation_sha256(&claim);
    let isolated_environment = match (bounded, expected_case) {
        (Some((_, _, environment, _)), Some((_, true))) => {
            let mut environment = environment.to_vec();
            isolate_regression_case(&attempt_dir, &mut environment)?;
            Some(environment)
        }
        _ => None,
    };
    let stdout_path = attempt_dir.join("stdout.out");
    let stderr_path = attempt_dir.join("stderr.out");
    let stdout = operation_create_file(&attempt_dir, "stdout.out")?;
    let stderr = operation_create_file(&attempt_dir, "stderr.out")?;
    let mut base = common.clone();
    for field in ["owner", "driver_attempt", "coordinator_revision"] {
        base.as_object_mut().unwrap().remove(field);
    }
    let mut started_hash = None;
    let mut request =
        dispatch::dispatch::RegressionProcessRequest::new(cwd, argv, &stdout, &stderr);
    if let Some((program, hash, environment, deadline)) = bounded {
        request = request.with_environment(isolated_environment.as_deref().unwrap_or(environment));
        if deadline {
            request = request.with_program(program, hash).with_deadlines(
                started,
                started + Duration::from_millis(limits.stop_ms),
                started + Duration::from_millis(limits.deadline_ms),
            );
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    let mut stage_failure = None;
    let mut in_process_result: Option<(i32, u64)> = None;
    let result = if let Some(body) = in_process.as_mut() {
        #[cfg(any(test, feature = "test-support"))]
        if recovery.is_some() {
            recovery_stage("process spawned")?;
        }
        let owner = std::process::id();
        let mut record = base.clone();
        record["record_kind"] = "started".into();
        record["claim_sha256"] = claim_hash.clone().into();
        record["process"] = serde_json::json!({"pid":owner,"process_birth":dispatch::dispatch::process_birth_identity(owner)});
        let bytes = build_operation_started(&record)?;
        let mut file = operation_create_file(&attempt_dir, "started.json")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        started_hash = Some(operation_sha256(&bytes));
        #[cfg(any(test, feature = "test-support"))]
        if recovery.is_some() {
            recovery_stage("started record saved")?;
        }
        let begun = Instant::now();
        let code = body(&stdout, &stderr)?;
        in_process_result = Some((code, begun.elapsed().as_millis() as u64));
        None
    } else {
        Some(dispatch::dispatch::run_contained_regression(
            &request,
            &mut |identity| {
                #[cfg(any(test, feature = "test-support"))]
                if recovery.is_some() {
                    if let Err(error) = recovery_stage("process spawned") {
                        stage_failure = Some(error.clone());
                        return Err(std::io::Error::other(error));
                    }
                }
                let mut started = base.clone();
                started["record_kind"] = "started".into();
                started["claim_sha256"] = claim_hash.clone().into();
                started["process"] = serde_json::json!({"pid":identity.pid(),"process_birth":identity.process_birth()});
                let bytes = build_operation_started(&started).map_err(std::io::Error::other)?;
                let mut file = operation_create_file(&attempt_dir, "started.json")
                    .map_err(std::io::Error::other)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                started_hash = Some(operation_sha256(&bytes));
                #[cfg(any(test, feature = "test-support"))]
                if recovery.is_some() {
                    if let Err(error) = recovery_stage("started record saved") {
                        stage_failure = Some(error.clone());
                        return Err(std::io::Error::other(error));
                    }
                }
                Ok(())
            },
        ))
    };
    #[cfg(any(test, feature = "test-support"))]
    if let Some(error) = stage_failure {
        return Err(error);
    }
    stdout.sync_all().map_err(|e| e.to_string())?;
    stderr.sync_all().map_err(|e| e.to_string())?;
    #[cfg(any(test, feature = "test-support"))]
    if recovery.is_some() {
        recovery_stage("output files written")?;
    }
    use dispatch::dispatch::RegressionProcessOutcome as Outcome;
    let duration_ms = match (&result, in_process_result) {
        (Some(result), _) => result.duration_ms(),
        (None, Some((_, millis))) => millis,
        (None, None) => 0,
    };
    let outcome_text = match (&result, in_process_result) {
        (Some(result), _) => format!("{:?}", result.outcome()),
        (None, Some((code, _))) => format!("Exited {{ code: Some({code}) }}"),
        (None, None) => String::new(),
    };
    let mut outcome = match (&result, in_process_result) {
        (None, Some((code, _))) => serde_json::json!({"kind":"exited","code":code}),
        (None, None) => {
            serde_json::json!({"kind":"unknown","stage":"Wait","error":"no operation body"})
        }
        (Some(result), _) => match result.outcome() {
            Outcome::NotStarted { error } => {
                serde_json::json!({"kind":"not_started","stage":"spawn","error":error,"provider_not_launched":true})
            }
            Outcome::Exited { code } => serde_json::json!({"kind":"exited","code":code}),
            Outcome::Terminated { reason } => {
                if let Some(process) = result.process() {
                    let reason = if bounded.is_none() {
                        "start_evidence_rejected".to_owned()
                    } else {
                        format!("{reason:?}")
                    };
                    serde_json::json!({"kind":"terminated","reason":reason,"cleanup":{"owner_pid":process.pid(),"process_birth":process.process_birth(),"containment":if cfg!(windows) {"windows_job"} else {"unix_process_group"},"confirmed_empty":true}})
                } else {
                    serde_json::json!({"kind":"not_started","stage":"pre_provider","error":UNIT_PRELAUNCH_DEADLINE_ERROR,"provider_not_launched":true})
                }
            }
            Outcome::Unconfirmed { stage, error } => {
                serde_json::json!({"kind":"unknown","stage":format!("{stage:?}"),"error":error})
            }
        },
    };
    if let Some((case, _)) =
        expected_case.filter(|_| outcome["kind"] == "exited" && outcome["code"] == 0)
    {
        let output = std::fs::read_to_string(&stdout_path).map_err(|e| e.to_string())?;
        if output
            .lines()
            .filter(|line| line.starts_with(&format!("test {case} ...")))
            .count()
            != 1
            || output
                .lines()
                .filter(|line| line.starts_with("test result:"))
                .count()
                != 1
            || !output.contains("test result: ok. 1 passed; 0 failed; 0 ignored;")
            || duration_ms > limits.deadline_ms
        {
            outcome = serde_json::json!({"kind":"unknown","stage":"coverage","error":"expected one completed exact case within budget"});
        }
    }
    let succeeded = outcome["kind"] == "exited" && outcome["code"] == 0;
    let outcome_record = outcome.clone();
    let mut record = base.clone();
    record["record_kind"] = "result".into();
    record["claim_sha256"] = claim_hash.clone().into();
    record["started_sha256"] = serde_json::json!(started_hash);
    record["outcome"] = outcome;
    record["duration_ms"] = duration_ms.into();
    record["stdout"] = serde_json::json!({"path":"stdout.out","sha256":operation_sha256(&std::fs::read(&stdout_path).map_err(|e| e.to_string())?)});
    record["stderr"] = serde_json::json!({"path":"stderr.out","sha256":operation_sha256(&std::fs::read(&stderr_path).map_err(|e| e.to_string())?)});
    let bytes = build_operation_result(&record)?;
    let mut file = operation_create_file(&attempt_dir, "result.json")?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(any(test, feature = "test-support"))]
    if recovery.is_some() {
        recovery_stage("result saved")?;
    }
    let mut terminal = base;
    terminal["record_kind"] = "terminal".into();
    terminal["claim_sha256"] = claim_hash.into();
    terminal["started_sha256"] = serde_json::json!(started_hash);
    terminal["result_sha256"] = operation_sha256(&bytes).into();
    terminal["driver_closure"] = serde_json::Value::Null;
    if let Some(driver) = driver.as_mut() {
        driver.defer_terminal(attempt_dir.clone(), terminal);
    } else {
        let bytes = build_operation_terminal(&terminal)?;
        let mut file = operation_create_file(&attempt_dir, "terminal.json")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        #[cfg(any(test, feature = "test-support"))]
        if recovery.is_some() {
            recovery_stage("terminal saved")?;
        }
    }
    println!(
        "REGRESSION: cargo {} outcome={} stdout={} stderr={}",
        argv.join(" "),
        outcome_text,
        stdout_path.display(),
        stderr_path.display()
    );
    Ok(RegressionRun {
        attempt_dir,
        succeeded,
        outcome: outcome_record,
        outcome_text: outcome_text,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn execute_regression_operation(
    workdir: &Path,
    source: &Path,
    task: &str,
    binding: serde_json::Value,
    cwd: &Path,
    argv: &[String],
    bounded: Option<(
        &Path,
        &str,
        &[(std::ffi::OsString, std::ffi::OsString)],
        bool,
    )>,
    expected_case: Option<(&str, bool)>,
    driver: Option<&mut dyn OperationDriver>,
    recovery: Option<&RecoverySuccessor>,
) -> Result<PathBuf, String> {
    let relative = pipeline::support::receipt_path::resolve_receipt_path(Some(source), None, "")?;
    let scope_root = workdir.join(relative.components().collect::<PathBuf>());
    let run = execute_regression_in_scope(
        &scope_root,
        task,
        binding,
        cwd,
        argv,
        bounded,
        expected_case,
        driver,
        recovery,
        RegressionLimits::regression_default_limits(),
    )?;
    if !run.succeeded {
        return Err(format!(
            "regression did not succeed: cargo {}: {}; stdout={}",
            argv.join(" "),
            run.outcome_text,
            run.attempt_dir.join("stdout.out").display()
        ));
    }
    Ok(run.attempt_dir)
}
