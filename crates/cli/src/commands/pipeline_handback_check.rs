//! Deterministic continuation authority for an active pipeline invocation.
//!
//! This is deliberately a small, internal checker.  It consumes durable prompt
//! state and receipts; it never treats conversational claims as evidence.
//!
//! Classification success is independent from terminal response authorization.
#![allow(dead_code, clippy::unnecessary_map_or)]

use super::converge_check::{
    audit_requirement_line, check_cursor_cleared, check_task_commit, check_three_surface_and_task,
    classify_phase, current_task_value, dispatch_phases_for, prompt_audit_requirement,
    scan_plan_log_dir, CurrentTaskValue, PhaseOutcome, PhaseVerdict,
};
use super::dispatch::{resolve_log_dir_override, resolve_receipt_path};
use super::finalize_check::{checked_task_ids, CheckState};
use super::pipeline_execution::{binding_path_text, resolve_worktree_root};
use gal_engine::ExitCode;
use pipeline::coordinator::{
    CheckpointKind, CheckpointReceipt, ContinuationProfile, CoordinatorState,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DECISIONS: [&str; 8] = [
    "continue",
    "goal-verified",
    "design-defect",
    "format-repair",
    "gal-defect",
    "human-required",
    "retry-ceiling",
    "stop-at",
];
/// The human-required reason of a prompt over the runtime limit.
pub(crate) const PROMPT_SIZE_REASON: &str = "prompt-size-exceeded";
pub(crate) const HUMAN_REASONS: [&str; 6] = [
    "security-protected-path",
    "goal-gaps-blocked",
    "head-drift",
    "boundary-scope-decision",
    "convergence-human-repair",
    PROMPT_SIZE_REASON,
];
const RUN_GOAL_BACKWARD_VERIFICATION: &str = "run-goal-backward-verification";
const NO_CONTINUE_ACTION: &str = "none";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandbackTuple {
    pub(crate) decision: String,
    pub(crate) reason: String,
    pub(crate) voluntary_response_authorized: bool,
    pub(crate) continue_action: String,
}

#[derive(Debug, Clone)]
struct Args {
    prompt: PathBuf,
    stop_at: Option<String>,
    receipt: PathBuf,
}

#[derive(Debug, Clone, Default)]
struct GoalRecord {
    values: BTreeMap<String, String>,
    generic_evidence: Vec<String>,
    must_haves: BTreeMap<usize, String>,
    commands: Vec<String>,
    schema_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoalBindingResult {
    prompt_path: bool,
    prompt_hash: bool,
    head: bool,
    checked_task_projection: bool,
    cursor: bool,
    must_haves: bool,
    commands: bool,
    verdict: bool,
}

#[derive(Debug, Clone)]
struct BindingIdentity {
    prompt_hash: String,
    head: String,
    executable_path: String,
    executable_sha256: String,
    execution_digest: String,
    execution_binding_sha256: String,
}

/// Answers the handback of a retired run whose live scope is gone. It writes the verified
/// archived receipt again and never computes a new binding. `false` means that live files or no
/// retired run decide.
fn replay_archived_handback(repo: &Path, scope: &str, receipt: &Path) -> Result<bool, String> {
    let directory = repo.join(".dev/pipeline").join(scope);
    if ["coordinator.json", "preflight.receipt.md"]
        .iter()
        .any(|name| directory.join(name).exists())
    {
        return Ok(false);
    }
    // A design stop is replayed for display only: nothing is written and no authority follows.
    if let Some((bytes, archive)) = super::report_capture::read_archived_stop_receipt(repo, scope)
        .map_err(|error| error.to_string())?
    {
        println!("{}", String::from_utf8_lossy(&bytes));
        println!("evidence_zip: {}", archive.display());
        return Ok(true);
    }
    let Some(handoff) = super::report_capture::read_archived_handoff(repo, scope)
        .map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    let bytes = handoff
        .handback_receipt()
        .ok_or("the success handoff holds no handback receipt")?;
    if let Some(parent) = receipt.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(receipt, bytes).map_err(|error| error.to_string())?;
    println!("{}", String::from_utf8_lossy(bytes));
    println!("success_handoff_sha256: {}", handoff.sha256);
    let identity = super::report_capture::ArchiveIdentity::Run(handoff.run_id.clone());
    let archive = super::report_capture::verify_run_archive(repo, &identity)
        .map_err(|error| error.to_string())?;
    println!("evidence_zip: {}", archive.path.display());
    Ok(true)
}

/// Resolve the runtime receipt identity shared by pipeline evidence commands.
/// A coordinator becomes authoritative only when it carries activation evidence.
pub(crate) fn runtime_receipt_identity(prompt: &Path, repo: &Path) -> Result<String, String> {
    let scope = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .ok_or("invalid prompt scope")?;
    let repo = resolve_worktree_root(repo);
    let coordinator = repo
        .join(".dev/pipeline")
        .join(scope)
        .join("coordinator.json");
    let state = super::report_capture::read_scope_file(&coordinator)
        .map_err(|e| format!("coordinator unreadable: {e}"))?
        .map(|bytes| {
            serde_json::from_slice::<CoordinatorState>(&bytes).map_err(|_| "coordinator malformed")
        })
        .transpose()?;
    let guarded = state.as_ref().is_some_and(|state| {
        state
            .activation_digest
            .as_deref()
            .is_some_and(|digest| !digest.trim().is_empty())
    });
    let executable = std::fs::canonicalize(
        std::env::current_exe().map_err(|e| format!("executable unavailable: {e}"))?,
    )
    .map_err(|e| format!("executable path unavailable: {e}"))?;
    let executable_path = binding_path_text(&executable);
    let executable_sha256 = format!(
        "{:x}",
        Sha256::digest(
            std::fs::read(&executable).map_err(|e| format!("executable unreadable: {e}"))?
        )
    );
    let prompt_sha256 = format!(
        "{:x}",
        Sha256::digest(std::fs::read(prompt).map_err(|e| format!("prompt unreadable: {e}"))?)
    );
    if !guarded {
        let fields = [
            "standalone",
            executable_path.as_str(),
            executable_sha256.as_str(),
            prompt_sha256.as_str(),
        ];
        let mut input = Vec::new();
        for field in fields {
            input.extend_from_slice(&(field.len() as u64).to_be_bytes());
            input.extend_from_slice(field.as_bytes());
        }
        let digest = format!("{:x}", Sha256::digest(input));
        let envelope = super::finalize_check::receipt_envelope(Some("standalone"), Some(prompt))?;
        return Ok(format!(
            "binding_scope: standalone\nexecution_digest: {digest}\nexecution_binding_sha256: {}\nprompt_sha256: {prompt_sha256}\nexecutable_path: {executable_path}\nexecutable_sha256: {executable_sha256}\n",
            envelope.execution_binding_sha256
        ));
    }
    let state = state.expect("guarded coordinator state");
    if state.profile != ContinuationProfile::CodexStopV1 {
        return Err("coordinator is not guarded".into());
    }
    let binding = state
        .execution_binding
        .as_ref()
        .ok_or("coordinator binding missing")?;
    let root = std::fs::canonicalize(&repo).map_err(|e| e.to_string())?;
    if binding.binding_scope != format!("coordinator:{scope}")
        || binding.worktree_root != binding_path_text(&root)
        || binding.executable_path != executable_path
        || binding.executable_sha256 != executable_sha256
    {
        return Err("coordinator execution identity mismatch".into());
    }
    let digest = binding.digest().map_err(|e| e.to_string())?;
    let (coordinator, citation) = match std::fs::canonicalize(&coordinator) {
        Ok(path) => (path.to_string_lossy().replace('\\', "/"), String::new()),
        Err(error) => {
            let handoff = super::report_capture::archived_handoff_for(&coordinator)?
                .ok_or_else(|| error.to_string())?;
            let citation = format!("success_handoff_sha256: {}\n", handoff.sha256);
            let path = handoff
                .coordinator_path
                .ok_or("the success handoff names no coordinator path")?;
            (path, citation)
        }
    };
    Ok(format!(
        "binding_scope: coordinator:{scope}\nplan_scope: {scope}\ncoordinator_path: {}\nexecution_digest: {digest}\nexecution_binding_sha256: {digest}\nprompt_sha256: {prompt_sha256}\nexecutable_path: {executable_path}\nexecutable_sha256: {executable_sha256}\n{citation}",
        coordinator
    ))
}

impl GoalBindingResult {
    pub(crate) fn predicate_states(
        &self,
    ) -> impl Iterator<Item = (&'static str, Option<bool>)> + '_ {
        [
            ("prompt-path", Some(self.prompt_path)),
            ("prompt-hash", Some(self.prompt_hash)),
            ("head", Some(self.head)),
            (
                "checked-task-projection",
                Some(self.checked_task_projection),
            ),
            ("cursor", Some(self.cursor)),
            ("must-haves", Some(self.must_haves)),
            ("commands", Some(self.commands)),
            ("verdict", Some(self.verdict)),
        ]
        .into_iter()
    }

    pub(crate) fn passed(&self) -> bool {
        self.predicate_states()
            .all(|(_, state)| state.unwrap_or(true))
    }

    pub(crate) fn failed_predicates(&self) -> Vec<&'static str> {
        self.predicate_states()
            .filter_map(|(name, state)| (state == Some(false)).then_some(name))
            .collect()
    }
}

pub(crate) trait GoalBindingEvaluation: Sized {
    fn from_goal_binding(result: GoalBindingResult) -> Self;
    fn from_goal_binding_failure() -> Self;
}

impl GoalBindingEvaluation for GoalBindingResult {
    fn from_goal_binding(result: GoalBindingResult) -> Self {
        result
    }

    fn from_goal_binding_failure() -> Self {
        Self {
            prompt_path: false,
            prompt_hash: false,
            head: false,
            checked_task_projection: false,
            cursor: false,
            must_haves: false,
            commands: false,
            verdict: false,
        }
    }
}

impl GoalBindingEvaluation for bool {
    fn from_goal_binding(result: GoalBindingResult) -> Self {
        result.passed()
    }

    fn from_goal_binding_failure() -> Self {
        false
    }
}

#[derive(Debug, Clone, Default)]
struct HumanHandback {
    reason: String,
    status: String,
    task: String,
    phase: String,
    producer: String,
    producer_state: String,
    next_human_step: String,
    what_to_check: String,
    expected_result: String,
    pass_fail_rule: String,
    head: String,
    baseline_head: Option<String>,
    observed_head: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut prompt = None;
    let mut stop_at = None;
    let mut receipt = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--stop-at" => stop_at = Some(it.next().ok_or("--stop-at requires a task id")?.clone()),
            "--receipt" => {
                let value = it.next().ok_or("--receipt requires a path")?;
                super::dispatch::reject_tracked_receipt_path(
                    value,
                    &std::env::current_dir().map_err(|e| e.to_string())?,
                )?;
                receipt = Some(PathBuf::from(value))
            }
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s if prompt.is_none() => prompt = Some(PathBuf::from(s)),
            _ => return Err("unexpected extra argument".to_string()),
        }
    }
    let prompt = prompt.ok_or("pipeline-handback-check requires a <prompt> path")?;
    let receipt = match receipt {
        Some(path) => path,
        None => resolve_receipt_path(Some(&prompt), None, "pipeline-handback-check.receipt.md")
            .map_err(|error| format!("receipt scope resolution: {error}"))?,
    };
    Ok(Args {
        prompt,
        stop_at,
        receipt,
    })
}

fn canonical_prompt(path: &Path, repo: &Path) -> Result<PathBuf, String> {
    let candidate = if path.extension().and_then(|x| x.to_str()) == Some("md")
        && path
            .file_name()
            .and_then(|x| x.to_str())
            .map_or(false, |x| !x.ends_with(".prompt.md"))
    {
        let prompt = path.with_file_name(format!(
            "{}.prompt.md",
            path.file_stem()
                .and_then(|x| x.to_str())
                .unwrap_or_default()
        ));
        if prompt.exists() {
            prompt
        } else {
            path.to_path_buf()
        }
    } else {
        path.to_path_buf()
    };
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        repo.join(candidate)
    };
    std::fs::canonicalize(&absolute).map_err(|e| format!("prompt not readable: {e}"))
}

fn sha256(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("prompt not readable: {e}"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// A recorded digest must be 64 hex characters before it is compared. Without
/// this an empty recorded value matched an empty computed value, mirroring the
/// `valid_head` guard the sibling predicate already had.
fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn git_head(repo: &Path) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("git spawn failed: {e}"))?;
    if !out.status.success() {
        return Err("git HEAD unavailable".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn parse_key_values(text: &str) -> GoalRecord {
    let mut record = GoalRecord::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((key, value)) = trimmed.split_once(':') {
            let exact_key = key.trim();
            let key = exact_key.to_ascii_lowercase().replace([' ', '-'], "_");
            let value = value.trim().trim_matches('`').to_string();
            if key == "command" || key == "commands" {
                if !value.is_empty() {
                    record.commands.push(value);
                }
            } else if key == "evidence" {
                if !value.is_empty() {
                    record.generic_evidence.push(value);
                }
            } else if exact_key.starts_with("must_have") {
                match must_have_index(exact_key) {
                    Some(index) if !value.is_empty() => {
                        if record.must_haves.insert(index, value).is_some() {
                            record.schema_error = true;
                        }
                    }
                    _ => record.schema_error = true,
                }
            } else if key.starts_with("must_have") {
                record.schema_error = true;
            } else {
                record.values.insert(key, value);
            }
        }
    }
    record
}

fn must_have_index(key: &str) -> Option<usize> {
    let suffix = key.strip_prefix("must_have_")?;
    let index = suffix.parse::<usize>().ok()?;
    (index > 0 && suffix == index.to_string()).then_some(index)
}

fn complete_must_haves(record: &GoalRecord) -> bool {
    !record.schema_error
        && !record.must_haves.is_empty()
        && record
            .must_haves
            .keys()
            .copied()
            .eq(1..=record.must_haves.len())
}

fn value<'a>(record: &'a GoalRecord, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| record.values.get(*name).map(String::as_str))
}

fn valid_head(value: &str) -> bool {
    (7..=40).contains(&value.len()) && value.chars().all(|c| c.is_ascii_hexdigit())
}
fn task_id(value: &str) -> bool {
    value.len() > 2 && value.starts_with("T-") && value[2..].chars().all(|c| c.is_ascii_digit())
}

fn checked_projection(text: &str) -> String {
    let checked = checked_task_ids(text).into_iter().collect::<Vec<_>>();
    checked.join(",")
}

fn normalize_path_str(s: &str) -> String {
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    s.replace('\\', "/")
}

fn normalize_path(p: &Path) -> String {
    normalize_path_str(&p.to_string_lossy())
}

fn path_matches(recorded: &str, expected_path: &Path, repo: &Path) -> bool {
    let norm_expected = normalize_path(expected_path);
    let norm_recorded = normalize_path_str(recorded);
    if norm_recorded == norm_expected {
        return true;
    }
    let norm_abs_recorded = normalize_path(&repo.join(recorded));
    norm_abs_recorded == norm_expected
}

pub(crate) fn evaluate_goal_binding<T: GoalBindingEvaluation>(
    prompt_path: &Path,
    prompt: &str,
    repo: &Path,
) -> T {
    // Hash the bytes the caller already validated. The previous second read
    // went to disk unvalidated, so the attested hash could describe bytes that
    // were never the bytes evaluated, and a read failure degraded to an empty
    // string that an empty recorded value then matched.
    let hash = format!("{:x}", Sha256::digest(prompt.as_bytes()));
    let head = git_head(repo).unwrap_or_default();
    let goal_path =
        match resolve_receipt_path(Some(prompt_path), None, "goal-verification.receipt.md") {
            Ok(path) => path,
            Err(_) => return T::from_goal_binding_failure(),
        };
    let goal = std::fs::read_to_string(&goal_path)
        .ok()
        .map(|x| parse_key_values(&x));
    let record = goal.as_ref();
    let recorded_head = record
        .and_then(|record| value(record, &["head", "git_head"]))
        .unwrap_or("");
    let result = GoalBindingResult {
        prompt_path: record
            .and_then(|record| value(record, &["prompt_path"]))
            .is_some_and(|val| path_matches(val, prompt_path, repo)),
        prompt_hash: record
            .and_then(|record| value(record, &["prompt_sha256", "prompt_hash"]))
            .is_some_and(|value| valid_sha256(value) && value.eq_ignore_ascii_case(&hash)),
        head: valid_head(recorded_head)
            && (recorded_head == head || head.starts_with(recorded_head)),
        checked_task_projection: record
            .and_then(|record| value(record, &["checked_tasks", "task_projection"]))
            .is_some_and(|value| value == checked_projection(prompt)),
        cursor: matches!(current_task_value(prompt), CurrentTaskValue::Cleared),
        must_haves: record.is_some_and(complete_must_haves),
        commands: record.is_some_and(|record| !record.commands.is_empty()),
        verdict: record
            .and_then(|record| value(record, &["verdict"]))
            .is_some_and(|value| value == "VERIFIED"),
    };
    T::from_goal_binding(result)
}

fn parse_human_blocks(prompt: &str) -> Vec<HumanHandback> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = prompt.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let Some(reason) = line.trim().strip_prefix("#### Human Handback — ") else {
            continue;
        };
        let mut block = HumanHandback {
            reason: reason.trim().to_string(),
            ..Default::default()
        };
        for row in lines
            .iter()
            .skip(index + 1)
            .take_while(|row| !row.trim().starts_with("#### "))
            .take(16)
        {
            let row = row.trim();
            let row = row.strip_prefix("- ").unwrap_or(row);
            let Some((key, value)) = row.split_once(':') else {
                continue;
            };
            let value = value.trim().to_string();
            match key.trim() {
                "Status" => block.status = value,
                "Reason" => block.reason = value,
                "Task" => block.task = value,
                "Phase" => block.phase = value,
                "Producer" => block.producer = value,
                "Producer state" => block.producer_state = value,
                "Next human step" => block.next_human_step = value,
                "What to check" => block.what_to_check = value,
                "Expected result" => block.expected_result = value,
                "Pass/fail rule" => block.pass_fail_rule = value,
                "Git HEAD" => block.head = value,
                "Baseline HEAD" => block.baseline_head = Some(value),
                "Observed HEAD" => block.observed_head = Some(value),
                _ => {}
            }
        }
        blocks.push(block);
    }
    blocks
}

fn expected_producer(reason: &str) -> &'static str {
    match reason {
        "security-protected-path" => "AUDITOR",
        "goal-gaps-blocked" => "VERIFY",
        "head-drift" => "PIPELINE",
        "boundary-scope-decision" => "BOUNDARY",
        "convergence-human-repair" => "CONVERGE",
        PROMPT_SIZE_REASON => "PIPELINE",
        _ => "",
    }
}

fn valid_human(prompt: &str, reason: &str, task: &str, phase: &str, head: &str) -> bool {
    if !HUMAN_REASONS.contains(&reason) {
        return false;
    }
    let open_blocks = parse_human_blocks(prompt)
        .into_iter()
        .filter(|block| block.status == "OPEN")
        .collect::<Vec<_>>();
    if open_blocks.len() != 1 {
        return false;
    }
    let block = &open_blocks[0];
    if block.status != "OPEN"
        || block.reason != reason
        || block.task != task
        || block.phase != phase
        || block.producer != expected_producer(reason)
        || block.producer_state.is_empty()
        || block.next_human_step.is_empty()
        || block.what_to_check.is_empty()
        || block.expected_result.is_empty()
        || block.pass_fail_rule.is_empty()
        || block.head != head
    {
        return false;
    }
    if !valid_head(&block.head) {
        return false;
    }
    if reason == "head-drift" {
        match (&block.baseline_head, &block.observed_head) {
            (Some(base), Some(observed)) => {
                valid_head(base) && valid_head(observed) && base != observed && observed == head
            }
            _ => false,
        }
    } else {
        true
    }
}

fn convergence(prompt_path: &Path, prompt: &str, repo: &Path, task: &str) -> bool {
    if matches!(
        super::documentation_verification::verified_task(repo, prompt_path, prompt, task),
        Some(Err(_))
    ) {
        return false;
    }
    let surface = check_three_surface_and_task(task, prompt_path, prompt, repo);
    let commit = check_task_commit(task, prompt, repo);
    let cursor = check_cursor_cleared(task, prompt);
    if [surface.state, commit.state, cursor.state]
        .iter()
        .any(|s| *s != CheckState::Pass)
    {
        return false;
    }
    let dir = match resolve_log_dir_override(repo, Some(prompt_path), Some(task)) {
        Ok(Some(dir)) => dir,
        Ok(None) | Err(_) => return false,
    };
    let scan = scan_plan_log_dir(&dir, task);
    if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
        return false;
    }
    let recovered =
        match super::implementation_recovery::read_recovery(repo, prompt_path, prompt, task) {
            Ok(recovered) => recovered.is_some(),
            Err(_) => return false,
        };
    dispatch_phases_for(prompt_path, prompt, task)
        .iter()
        .all(|phase| {
            if *phase == "implement" && recovered {
                return true;
            }
            if *phase == "test" && !scan.attempts_by_phase.contains_key("test") {
                return super::converge_check::test_without_dispatch(
                    repo,
                    prompt_path,
                    prompt,
                    task,
                )
                .state
                    == CheckState::Pass;
            }
            scan.attempts_by_phase
                .get(*phase)
                .map_or(false, |attempts| {
                    let verdict = if recovered && matches!(*phase, "test" | "audit") {
                        super::converge_check::recovered_verification_verdict(phase, attempts)
                    } else {
                        classify_phase(attempts, true, false)
                    };
                    matches!(
                        verdict,
                        PhaseVerdict::Outcome(
                            PhaseOutcome::DispatchOffload | PhaseOutcome::RecoveredInConversation
                        )
                    )
                })
        })
}

/// A routed attempt must name an executor other than `host-subagent`. The log
/// header parser drops empty header values, so a present executor is never empty.
fn has_routed_executor(headers: &BTreeMap<String, String>) -> bool {
    headers
        .get("executor")
        .is_some_and(|executor| executor != "host-subagent")
}

fn has_valid_route_digest(headers: &BTreeMap<String, String>) -> bool {
    headers.get("route_digest").is_some_and(|digest| {
        let Some(hex) = digest.strip_prefix("sha256:") else {
            return false;
        };
        hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn coordinator_route_binding(scope: &Path) -> Option<(String, String, String)> {
    let state: Value =
        serde_json::from_slice(&std::fs::read(scope.join("coordinator.json")).ok()?).ok()?;
    let attempt = state.get("active_attempt").filter(|value| !value.is_null());
    let task = attempt
        .and_then(|value| value.get("task_id"))
        .or_else(|| state.get("task_id"))?
        .as_str()?
        .to_owned();
    let phase = attempt
        .and_then(|value| value.get("phase"))
        .or_else(|| state.get("phase"))?
        .as_str()?
        .to_owned();
    if let Some(digest) = attempt
        .and_then(|value| value.pointer("/route_binding/digest"))
        .and_then(Value::as_str)
    {
        if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some((task, phase, format!("sha256:{digest}")));
        }
    }
    let evidence = state.get("last_verified_evidence")?.as_str()?;
    let digest = evidence.split("route_digest=").nth(1)?.split(';').next()?;
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| (task, phase, digest.to_owned()))
}

fn attempt_matches_pin(
    headers: &BTreeMap<String, String>,
    _phase: dispatch::stage::Phase,
    pin: Option<&super::pipeline_preflight::PreflightPin>,
) -> bool {
    let routed = !headers.contains_key("host") && has_routed_executor(headers);
    if headers.contains_key("route_digest") && !has_valid_route_digest(headers) {
        return false;
    }
    let pinned_host_attempt = pin.and_then(|pin| pin.host.as_deref()).is_some_and(|host| {
        headers.get("executor").map(String::as_str) == Some("host-subagent")
            && headers.get("host").map(String::as_str) == Some(host)
    });
    routed || pinned_host_attempt
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HostDispatchIssue {
    task: String,
    phase: String,
    reason: HostDispatchReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HostDispatchReason {
    ExecutorMismatch,
    ModeMismatch,
    NotCompleted,
    NoWritebackWithoutWitness,
    InvalidImplementationRecovery,
    MalformedLog,
    UnreadableLogDirectory,
    UnexpectedDispatchScope,
    RequiredAttemptMissing,
    EvidenceChainInvalid,
    LegacyExpectedOnly,
}

impl HostDispatchReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::ExecutorMismatch => "executor-mismatch",
            Self::ModeMismatch => "mode-mismatch",
            Self::NotCompleted => "not-completed",
            Self::NoWritebackWithoutWitness => "no-writeback-without-witness",
            Self::InvalidImplementationRecovery => "invalid-implementation-recovery",
            Self::MalformedLog => "malformed-log",
            Self::UnreadableLogDirectory => "unreadable-log-directory",
            Self::UnexpectedDispatchScope => "unexpected-dispatch-scope",
            Self::RequiredAttemptMissing => "required-attempt-missing",
            Self::EvidenceChainInvalid => "evidence-chain-invalid",
            Self::LegacyExpectedOnly => "legacy-expected-only",
        }
    }
}

/// Every dispatch phase, longest name first so a hyphenated phase is matched
/// as a whole before any phase whose name it contains.
fn dispatch_phase_names_longest_first() -> Vec<&'static str> {
    use dispatch::stage::Phase;
    let mut names: Vec<&'static str> = [
        Phase::Implement,
        Phase::Test,
        Phase::Audit,
        Phase::Investigate,
        Phase::FinalizeReview,
    ]
    .into_iter()
    .map(Phase::as_str)
    .collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names
}

/// The dispatch phase a log file name carries as a whole `-phase-` token, or
/// `unknown` when the name carries none.
fn log_file_phase(file: &str) -> &'static str {
    dispatch_phase_names_longest_first()
        .into_iter()
        .find(|phase| {
            file.contains(&format!("-{phase}-")) || file.ends_with(&format!("-{phase}.log"))
        })
        .unwrap_or("unknown")
}

/// A phase name read from a log keeps its value in the issue line. A byte that
/// cannot stand in one issue token is percent-encoded, so the line grammar
/// holds and the read name stays recoverable. An empty name establishes no
/// phase and is attributed as `unknown`.
fn attributable_phase(name: &str) -> String {
    if name.is_empty() {
        return "unknown".to_string();
    }
    let mut token = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            token.push(char::from(byte));
        } else {
            token.push_str(&format!("%{byte:02X}"));
        }
    }
    token
}

/// Order issues by task, phase, then reason text, and drop exact repeats.
fn sort_host_issues(issues: &mut Vec<HostDispatchIssue>) {
    issues.sort_by(|left, right| {
        (&left.task, &left.phase, left.reason.as_str()).cmp(&(
            &right.task,
            &right.phase,
            right.reason.as_str(),
        ))
    });
    issues.dedup();
}

fn test_degrade_reason<'a>(
    attempts: &'a [super::converge_check::AttemptEvidence],
    task: &str,
    dir: &Path,
    pin: Option<&super::pipeline_preflight::PreflightPin>,
) -> Option<&'a str> {
    let pin = pin?;
    if pin.dispatch_mode != super::pipeline_preflight::DispatchMode::Routed || attempts.len() < 2 {
        return None;
    }
    let host = &attempts.last()?.headers;
    let prior = &attempts[attempts.len() - 2].headers;
    let reason = prior.get("terminal_state")?.as_str();
    if !matches!(reason, "timeout-midrun" | "workdir-changed")
        || !has_routed_executor(prior)
        || prior.contains_key("host")
        || host.get("executor")?.as_str() != "host-subagent"
        || host.get("host")?.as_str() != pin.host.as_deref()?
        || host.get("terminal_state")?.as_str() != "completed"
    {
        return None;
    }
    if attempts
        .iter()
        .filter(|a| a.headers.get("executor").map(String::as_str) == Some("host-subagent"))
        .count()
        != 1
    {
        return None;
    }
    for key in ["task_id", "phase", "git_head"] {
        if prior.get(key).is_none_or(|v| v.is_empty()) || prior.get(key) != host.get(key) {
            return None;
        }
    }
    if prior.get("task_id")?.as_str() != task
        || prior.get("phase")?.as_str() != "test"
        || prior.get("attempt_id").is_none_or(|v| v.is_empty())
        || host.get("attempt_id").is_none_or(|v| v.is_empty())
        || prior.get("attempt_id") == host.get("attempt_id")
    {
        return None;
    }
    let receipt = std::fs::read_to_string(dir.join(format!("{task}-test.receipt.md"))).ok()?;
    if !host_verification_independence(&receipt) {
        return None;
    }
    Some(reason)
}

/// Newest required provider obligation of one scope and phase, taken from the
/// verified evidence chains.
#[derive(Debug, Clone)]
struct RequiredAttempt {
    attempt_id: String,
    mode: String,
    host_identity: Option<String>,
    route_sha256: Option<String>,
    recorded_at: u64,
}

impl RequiredAttempt {
    /// True when the log that carries the attempt id agrees with the published
    /// disposition. A host obligation matches on mode, executor and host identity.
    /// A routed obligation matches on mode and, where both name one, on the route
    /// digest. A host log is never compared on a route digest.
    fn matches_log(&self, headers: &BTreeMap<String, String>) -> bool {
        let host_log = headers.get("executor").map(String::as_str) == Some("host-subagent");
        match self.mode.as_str() {
            "host-subagent" => {
                host_log
                    && self.host_identity.as_deref().is_none_or(|published| {
                        headers
                            .get("host")
                            .is_none_or(|logged| logged.as_str() == published)
                    })
            }
            "routed" => {
                !host_log
                    && !headers.contains_key("host")
                    && match (&self.route_sha256, headers.get("route_digest")) {
                        (Some(published), Some(logged)) => published == logged,
                        _ => true,
                    }
            }
            _ => false,
        }
    }
}

/// Facts that decide whether a v1-only announcement of an attempt is legacy evidence
/// of a run that upgraded in the middle.
#[derive(Debug, Default)]
struct LegacyAllowance {
    /// Attempt ids announced by a v1 expected record.
    announced: std::collections::BTreeSet<String>,
    /// Whole second of the earliest v2 publication of the plan evidence.
    first_v2_secs: Option<u64>,
    /// Scopes and phases whose chain holds a valid documentation checkpoint and no
    /// model obligation.
    documented: std::collections::BTreeSet<(String, String)>,
    /// True when the plan evidence holds no v2 publication at all and the pinned run
    /// was created before the v2 rule landed. Such a run never had a chance to
    /// publish v2 evidence, so its attempts are legacy evidence as a whole.
    pre_v2_pin: bool,
}

/// Committer time, in whole epoch seconds, of commit 6652481fd, which made the
/// handback refuse v1-only attempts of a pinned run. A run pinned before this time
/// ran on a binary without the v2 rule. It was found in the Git history with
/// `git log -S LegacyExpectedOnly` and is 2026-11-18T19:44:01+08:00.
const V2_RULE_LANDED_EPOCH_SECS: u64 = 1_795_002_241;

/// The epoch seconds that a run id of the form `<epoch seconds>-<process id>` carries.
/// Any other form, a zero part, or a time outside a plausible range is unreadable, so
/// the caller treats the run as not predating the v2 rule.
fn run_id_epoch_secs(run_id: &str) -> Option<u64> {
    let (secs, process) = run_id.split_once('-')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(secs) || !digits(process) || process.parse::<u64>().ok()? == 0 {
        return None;
    }
    let secs: u64 = secs.parse().ok()?;
    // 2020-01-01 to 2100-01-01 covers every real run and rejects stray numbers.
    (1_577_836_800..4_102_444_800)
        .contains(&secs)
        .then_some(secs)
}

/// True when the pinned run was created before the v2 rule landed.
fn pin_predates_v2_rule(run_id: &str) -> bool {
    run_id_epoch_secs(run_id).is_some_and(|created| created < V2_RULE_LANDED_EPOCH_SECS)
}

impl LegacyAllowance {
    /// True when the attempt started before the first v2 publication, or belongs to a
    /// documentation phase that needs no model obligation. An unreadable start time
    /// is never grandfathered.
    fn grandfathers(&self, task: &str, phase: &str, headers: &BTreeMap<String, String>) -> bool {
        if self
            .documented
            .contains(&(task.to_owned(), phase.to_owned()))
        {
            return true;
        }
        let started = headers
            .get("timestamp_start")
            .and_then(|value| dispatch::host_session::epoch_seconds(value).ok());
        match self.first_v2_secs {
            Some(first) => matches!(started, Some(start) if start < first),
            // No v2 publication exists. Only a run pinned before the v2 rule landed is
            // legacy, and only an attempt that started before that time with a
            // readable start. Any other run stays refused.
            None => {
                self.pre_v2_pin
                    && matches!(started, Some(start) if start < V2_RULE_LANDED_EPOCH_SECS)
            }
        }
    }
}

type RequiredAttempts = BTreeMap<(String, String), RequiredAttempt>;

/// Reads the verified required evidence of the plan and returns the newest required
/// provider obligation of every scope and phase. Unreadable or inconsistent evidence
/// becomes an issue and never an empty answer. An unreadable store location means no
/// evidence was ever published.
fn required_attempts(
    prompt_path: &Path,
    repo: &Path,
    pin: Option<&super::pipeline_preflight::PreflightPin>,
) -> (RequiredAttempts, Vec<HostDispatchIssue>, LegacyAllowance) {
    use super::usage_capture as capture;
    let mut issues = Vec::new();
    let mut required = RequiredAttempts::new();
    let mut legacy = LegacyAllowance::default();
    let invalid = |issues: &mut Vec<HostDispatchIssue>, task: &str, phase: &str| {
        issues.push(host_issue(
            task,
            phase,
            HostDispatchReason::EvidenceChainInvalid,
        ));
    };
    let Ok(common_dir) = super::usage::git_common_dir_in(repo) else {
        return (required, issues, legacy);
    };
    let Ok(store) = pipeline::report::EvidenceStore::open(&common_dir) else {
        return (required, issues, legacy);
    };
    let Ok(prompt) = std::fs::canonicalize(prompt_path) else {
        return (required, issues, legacy);
    };
    let Ok(plan_scope) = super::dispatch::resolve_scope(&prompt) else {
        return (required, issues, legacy);
    };
    let worktree = capture::evidence_path_text(
        &std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf()),
    );
    let prompt_text = capture::evidence_path_text(&prompt);
    let fixed = capture::plan_evidence_run_id(&common_dir, Path::new(&worktree), &prompt);
    let mut runs = vec![fixed.clone()];
    match capture::read_pin_bindings(&store, &fixed, &worktree, &prompt_text, &plan_scope) {
        Ok(bound) => runs.extend(bound),
        Err(_) => invalid(&mut issues, "unknown", "unknown"),
    }
    if let Some(pin) = pin {
        runs.push(pin.run_id.clone());
    }
    runs.sort();
    runs.dedup();
    for run in runs {
        match capture::legacy_expected_attempts(&store, &run) {
            Ok(found) => legacy.announced.extend(found),
            Err(_) => invalid(&mut issues, "unknown", "unknown"),
        }
        let chains =
            match capture::read_plan_chains(&store, &run, &worktree, &prompt_text, &plan_scope) {
                Ok(chains) => chains,
                Err(_) => {
                    invalid(&mut issues, "unknown", "unknown");
                    continue;
                }
            };
        for ((scope_id, phase), events) in &chains {
            let mut valid_checkpoint = false;
            for event in events {
                let first_secs = event.recorded_at_unix_ms / 1000;
                legacy.first_v2_secs = Some(
                    legacy
                        .first_v2_secs
                        .map_or(first_secs, |known| known.min(first_secs)),
                );
                let content = &event.content;
                if content["kind"] != "documentation_checkpoint" {
                    continue;
                }
                let reference = &content["accepted_evidence_ref"];
                let accepted = reference["run_id"]
                    .as_str()
                    .zip(reference["event_id"].as_str());
                let valid = accepted.is_some_and(|(run_id, event_id)| {
                    store.read(run_id, event_id).is_ok_and(|record| {
                        record.source_kind == "documentation-accepted"
                            && record.task_id.as_deref() == Some(scope_id.as_str())
                            && reference["sha256"].as_str() == Some(record.content_hash.as_str())
                    })
                });
                if !valid {
                    invalid(&mut issues, scope_id, phase);
                } else {
                    valid_checkpoint = true;
                }
            }
            let Some((expected, disposition)) = capture::latest_required(events) else {
                if valid_checkpoint {
                    legacy.documented.insert((scope_id.clone(), phase.clone()));
                }
                continue;
            };
            let Some(disposition) = disposition else {
                issues.push(host_issue(
                    scope_id,
                    phase,
                    HostDispatchReason::RequiredAttemptMissing,
                ));
                continue;
            };
            let candidate = RequiredAttempt {
                attempt_id: expected.attempt_id.clone().unwrap_or_default(),
                mode: disposition.content["resolved_mode"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                host_identity: expected.content["host_identity"]
                    .as_str()
                    .map(str::to_owned),
                route_sha256: disposition.content["route_sha256"]
                    .as_str()
                    .map(str::to_owned),
                recorded_at: expected.recorded_at_unix_ms,
            };
            let slot = required.entry((scope_id.clone(), phase.clone()));
            match slot {
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    vacant.insert(candidate);
                }
                std::collections::btree_map::Entry::Occupied(mut occupied) => {
                    if candidate.recorded_at >= occupied.get().recorded_at {
                        occupied.insert(candidate);
                    }
                }
            }
        }
    }
    if legacy.first_v2_secs.is_none() {
        legacy.pre_v2_pin = pin.is_some_and(|pin| pin_predates_v2_rule(&pin.run_id));
    }
    (required, issues, legacy)
}

/// Scope names a handback judges: declared tasks, the finalize-review lifecycle
/// scope when it exists or carries evidence, and every scope with required evidence.
fn declared_scope_names(
    prompt: &str,
    scope: &Path,
    required: &RequiredAttempts,
) -> std::collections::BTreeSet<String> {
    let mut names: std::collections::BTreeSet<String> = checked_task_ids(prompt);
    names.extend(super::finalize_check::task_checkbox_projection(prompt).unchecked);
    names.extend(required.keys().map(|(scope_id, _)| scope_id.clone()));
    if scope
        .join(dispatch::stage::Phase::FinalizeReview.as_str())
        .is_dir()
    {
        names.insert(dispatch::stage::Phase::FinalizeReview.as_str().to_owned());
    }
    names
}

/// True when a directory holds a formal dispatch log, a GAL log header or a host
/// attempt manifest directory. A plain auxiliary log carries none of them.
fn auxiliary_dispatch_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if name == "host-attempts" {
                return true;
            }
            continue;
        }
        if !name.ends_with(".log") {
            continue;
        }
        let mut parts = name.split('-');
        let numbered = (0..3).all(|_| {
            parts
                .next()
                .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
        if numbered && log_file_phase(&name) != "unknown" {
            return true;
        }
        if let Ok(bytes) = std::fs::read(entry.path()) {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
            if head.contains("--- GAL DISPATCH ---")
                || (head.lines().any(|line| line.starts_with("attempt_id:"))
                    && head.lines().any(|line| line.starts_with("executor:")))
            {
                return true;
            }
        }
    }
    false
}

/// Resolves the judged scope directories under the plan log root. A linked, escaping or
/// non-directory scope path is an issue. A directory that is not a declared scope is
/// ignored unless it carries dispatch markers.
fn declared_scope_dirs(
    scope: &Path,
    declared: &std::collections::BTreeSet<String>,
    issues: &mut Vec<HostDispatchIssue>,
) -> Result<Vec<(String, PathBuf)>, HostDispatchIssue> {
    let unreadable =
        |name: &str| host_issue(name, "unknown", HostDispatchReason::UnreadableLogDirectory);
    match std::fs::symlink_metadata(scope) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(unreadable("unknown"))
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unreadable("unknown")),
    }
    let canonical_scope = std::fs::canonicalize(scope).ok();
    let mut dirs = Vec::new();
    for name in declared {
        let component_ok = !name.is_empty()
            && !name.bytes().all(|b| b == b'.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !component_ok {
            issues.push(unreadable(name));
            continue;
        }
        let path = scope.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                let escaped = canonical_scope.as_ref().is_none_or(|root| {
                    std::fs::canonicalize(&path).is_ok_and(|real| {
                        !super::usage_capture::evidence_path_text(&real).eq_ignore_ascii_case(
                            &super::usage_capture::evidence_path_text(&root.join(name)),
                        )
                    })
                });
                if meta.file_type().is_symlink() || !meta.is_dir() || escaped {
                    issues.push(unreadable(name));
                    continue;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                issues.push(unreadable(name));
                continue;
            }
        }
        dirs.push((name.clone(), path));
    }
    if let Ok(entries) = std::fs::read_dir(scope) {
        for entry in entries {
            let Ok(entry) = entry else {
                issues.push(unreadable("unknown"));
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                issues.push(unreadable(&name));
                continue;
            };
            if kind.is_dir()
                && !declared.contains(&name)
                && auxiliary_dispatch_marker(&entry.path())
            {
                issues.push(host_issue(
                    &name,
                    "unknown",
                    HostDispatchReason::UnexpectedDispatchScope,
                ));
            }
        }
    }
    Ok(dirs)
}

fn attempt_pin(
    headers: &BTreeMap<String, String>,
    current: Option<&super::pipeline_preflight::PreflightPin>,
    history: &[super::usage_capture::PinHistory],
) -> Option<super::pipeline_preflight::PreflightPin> {
    if history.is_empty() {
        return current.cloned();
    }
    let start = dispatch::host_session::epoch_seconds(headers.get("timestamp_start")?).ok()?;
    if let Some(record) = history
        .iter()
        .find(|record| record.effective_from_unix <= start && start < record.effective_until_unix)
    {
        return Some(super::pipeline_preflight::PreflightPin {
            host: (record.host != "none").then(|| record.host.clone()),
            dispatch_mode: if record.dispatch_mode == "routed" {
                super::pipeline_preflight::DispatchMode::Routed
            } else {
                super::pipeline_preflight::DispatchMode::HostSubagent
            },
            run_id: record.run_id.clone(),
        });
    }
    current.cloned()
}

fn load_attempt_pin_history(
    prompt_path: &Path,
    repo: &Path,
    pin: &super::pipeline_preflight::PreflightPin,
) -> Result<Vec<super::usage_capture::PinHistory>, String> {
    use super::usage_capture as capture;
    let Ok(common) = super::usage::git_common_dir_in(repo) else {
        return Ok(Vec::new());
    };
    let worktree = std::fs::canonicalize(repo).map_err(|e| e.to_string())?;
    let prompt = std::fs::canonicalize(prompt_path).map_err(|e| e.to_string())?;
    let scope = super::dispatch::resolve_scope(&prompt)?;
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    capture::read_pin_history(
        &store,
        &capture::plan_evidence_run_id(&common, &worktree, &prompt),
        &capture::evidence_path_text(&worktree),
        &capture::evidence_path_text(&prompt),
        &scope,
        &pin.run_id,
    )
}

fn host_dispatch_evidence(prompt_path: &Path, prompt: &str, repo: &Path) -> Vec<HostDispatchIssue> {
    use super::pipeline_preflight::{read_pin, PinError};
    let (pin, invalid_pin) = match read_pin(prompt_path) {
        Ok(pin) => (Some(pin), false),
        Err(PinError::Missing) => (None, false),
        Err(PinError::Unparseable) => (None, true),
    };
    let (history, history_invalid) = match pin
        .as_ref()
        .map(|pin| load_attempt_pin_history(prompt_path, repo, pin))
    {
        Some(Ok(history)) => (history, false),
        Some(Err(_)) => (Vec::new(), true),
        None => (Vec::new(), false),
    };
    let scope = match resolve_log_dir_override(repo, Some(prompt_path), None) {
        Ok(Some(scope)) => scope,
        _ => {
            return vec![host_issue(
                "unknown",
                "unknown",
                HostDispatchReason::UnreadableLogDirectory,
            )];
        }
    };
    let expected_route_binding = coordinator_route_binding(&scope);
    let mut issues = Vec::new();
    if history_invalid {
        issues.push(host_issue(
            "unknown",
            "unknown",
            HostDispatchReason::EvidenceChainInvalid,
        ));
    }
    let (required, required_issues, legacy) = required_attempts(prompt_path, repo, pin.as_ref());
    issues.extend(required_issues);
    let declared = declared_scope_names(prompt, &scope, &required);
    let scope_dirs = match declared_scope_dirs(&scope, &declared, &mut issues) {
        Ok(dirs) => dirs,
        Err(issue) => return vec![issue],
    };
    let independent = host_verification_independence(prompt);
    let mut any_host_attempt = false;
    for (task, task_dir) in scope_dirs {
        let recovered =
            match super::implementation_recovery::read_recovery(repo, prompt_path, prompt, &task) {
                Ok(recovered) => recovered.is_some(),
                Err(_) => {
                    issues.push(host_issue(
                        &task,
                        "implement",
                        HostDispatchReason::InvalidImplementationRecovery,
                    ));
                    false
                }
            };
        let scan = scan_plan_log_dir(&task_dir, &task);
        if scan.directory_unreadable.is_some() {
            issues.push(host_issue(
                &task,
                "unknown",
                HostDispatchReason::UnreadableLogDirectory,
            ));
        }
        for file in &scan.malformed_files {
            let phase = log_file_phase(file);
            issues.push(host_issue(&task, phase, HostDispatchReason::MalformedLog));
        }
        for (phase, attempts) in &scan.attempts_by_phase {
            let Ok(dispatch_phase) = dispatch::stage::Phase::from_str(phase) else {
                issues.push(host_issue(
                    &task,
                    &attributable_phase(phase),
                    HostDispatchReason::ModeMismatch,
                ));
                continue;
            };
            // Host evidence is judged per task phase so the issue set never
            // depends on directory iteration order.
            if attempts
                .iter()
                .any(|attempt| !attempt.headers.contains_key("executor"))
            {
                issues.push(host_issue(&task, phase, HostDispatchReason::MalformedLog));
            }
            let phase_has_host = attempts.iter().any(|attempt| {
                attempt.headers.get("executor").map(String::as_str) == Some("host-subagent")
                    || attempt.headers.contains_key("host")
            });
            any_host_attempt |= phase_has_host;
            let effective_idx = match required.get(&(task.clone(), phase.clone())) {
                Some(obligation) => {
                    let matching: Vec<usize> = attempts
                        .iter()
                        .enumerate()
                        .filter(|(_, attempt)| {
                            attempt.headers.get("attempt_id").map(String::as_str)
                                == Some(obligation.attempt_id.as_str())
                        })
                        .map(|(index, _)| index)
                        .collect();
                    match matching.as_slice() {
                        [index] => *index,
                        [] => {
                            issues.push(host_issue(
                                &task,
                                phase,
                                HostDispatchReason::RequiredAttemptMissing,
                            ));
                            continue;
                        }
                        _ => {
                            issues.push(host_issue(&task, phase, HostDispatchReason::MalformedLog));
                            continue;
                        }
                    }
                }
                None => match attempts.len().checked_sub(1) {
                    Some(index) => index,
                    None => continue,
                },
            };
            let effective = &attempts[effective_idx];
            let effective_pin = attempt_pin(&effective.headers, pin.as_ref(), &history);
            let degrade = if phase == "test" {
                let last_pin = attempts
                    .last()
                    .and_then(|attempt| attempt_pin(&attempt.headers, pin.as_ref(), &history));
                test_degrade_reason(attempts, &task, &task_dir, last_pin.as_ref())
            } else {
                None
            };
            if phase_has_host && (effective_pin.is_none() || (!independent && degrade.is_none())) {
                issues.push(host_issue(&task, phase, HostDispatchReason::ModeMismatch));
            }
            // A pinned run requires v2 publication, so an attempt that only a legacy
            // v1 expected record announces carries no required obligation. An attempt
            // that started before the first v2 publication of the plan evidence is
            // legacy evidence of a run that upgraded in the middle.
            if effective_pin.is_some()
                && !required.contains_key(&(task.clone(), phase.clone()))
                && effective
                    .headers
                    .get("attempt_id")
                    .is_some_and(|attempt| legacy.announced.contains(attempt))
                && !legacy.grandfathers(&task, phase, &effective.headers)
            {
                issues.push(host_issue(
                    &task,
                    phase,
                    HostDispatchReason::LegacyExpectedOnly,
                ));
            }
            if let Some(obligation) = required.get(&(task.clone(), phase.clone())) {
                if !obligation.matches_log(&effective.headers) {
                    issues.push(host_issue(&task, phase, HostDispatchReason::ModeMismatch));
                }
            }
            let effective_attempt = std::slice::from_ref(effective);
            let effective_verdict = classify_phase(effective_attempt, true, false);
            if matches!(&effective_verdict, PhaseVerdict::FailClosed(reason)
                if !reason.contains(" is 'no-writeback': phase exited cleanly"))
            {
                issues.push(host_issue(&task, phase, HostDispatchReason::NotCompleted));
            }
            let effective_host =
                effective.headers.get("executor").map(String::as_str) == Some("host-subagent");
            if effective.headers.contains_key("executor")
                && !attempt_matches_pin(&effective.headers, dispatch_phase, effective_pin.as_ref())
            {
                let reason = if effective_pin.as_ref().is_some_and(|pin| {
                    pin.dispatch_mode == super::pipeline_preflight::DispatchMode::HostSubagent
                }) {
                    HostDispatchReason::ExecutorMismatch
                } else {
                    HostDispatchReason::ModeMismatch
                };
                issues.push(host_issue(&task, phase, reason));
            }
            if !effective_host
                && expected_route_binding.as_ref().is_some_and(
                    |(bound_task, bound_phase, expected)| {
                        bound_task == &task
                            && bound_phase == phase
                            && effective.headers.get("route_digest").map(String::as_str)
                                != Some(expected)
                    },
                )
            {
                issues.push(host_issue(&task, phase, HostDispatchReason::ModeMismatch));
            }
            if effective.headers.get("terminal_state").map(String::as_str) == Some("no-writeback")
                && !effective_host
            {
                let has_witness = attempts[..effective_idx].iter().any(|candidate| {
                    candidate.headers.get("terminal_state").map(String::as_str) == Some("completed")
                        && !candidate.headers.contains_key("host")
                        && has_routed_executor(&candidate.headers)
                        && attempt_matches_pin(
                            &candidate.headers,
                            dispatch_phase,
                            attempt_pin(&candidate.headers, pin.as_ref(), &history).as_ref(),
                        )
                        && (!has_valid_route_digest(&candidate.headers)
                            || expected_route_binding.as_ref().is_none_or(
                                |(bound_task, bound_phase, expected)| {
                                    bound_task != &task
                                        || bound_phase != phase
                                        || candidate.headers.get("route_digest").map(String::as_str)
                                            == Some(expected)
                                },
                            ))
                        && matches!(
                            classify_phase(std::slice::from_ref(candidate), true, false),
                            PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
                        )
                });
                if !has_witness && !(phase == "implement" && recovered) {
                    issues.push(host_issue(
                        &task,
                        phase,
                        HostDispatchReason::NoWritebackWithoutWitness,
                    ));
                }
            }
        }
        for ((scope_id, phase), _) in required.iter() {
            if scope_id == &task && !scan.attempts_by_phase.contains_key(phase) {
                issues.push(host_issue(
                    &task,
                    phase,
                    HostDispatchReason::RequiredAttemptMissing,
                ));
            }
        }
    }
    // A malformed pin is attributed to the host attempts that needed it. With
    // no such attempt, no task or phase can be established.
    if invalid_pin && !any_host_attempt {
        issues.push(host_issue(
            "unknown",
            "unknown",
            HostDispatchReason::ModeMismatch,
        ));
    }
    sort_host_issues(&mut issues);
    issues
}

fn degraded_phases(prompt_path: &Path, repo: &Path) -> Vec<String> {
    let Ok(pin) = super::pipeline_preflight::read_pin(prompt_path) else {
        return Vec::new();
    };
    let Ok(Some(scope)) = resolve_log_dir_override(repo, Some(prompt_path), None) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(scope) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let task = entry.file_name().to_string_lossy().into_owned();
        let scan = scan_plan_log_dir(&entry.path(), &task);
        if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
            continue;
        }
        if let Some(attempts) = scan.attempts_by_phase.get("test") {
            if let Some(reason) = test_degrade_reason(attempts, &task, &entry.path(), Some(&pin)) {
                lines.push(format!(
                    "degraded_phase: task={task} phase=test reason={reason}"
                ));
            }
        }
    }
    lines.sort();
    lines
}

fn host_issue(task: &str, phase: &str, reason: HostDispatchReason) -> HostDispatchIssue {
    HostDispatchIssue {
        task: task.to_string(),
        phase: phase.to_string(),
        reason,
    }
}

fn host_verification_independence(prompt: &str) -> bool {
    let markers = prompt
        .lines()
        .filter_map(|line| {
            line.trim()
                .trim_start_matches("- ")
                .strip_prefix("Verification Independence:")
        })
        .collect::<Vec<_>>();
    markers.len() == 1 && markers[0].trim() == "DEGRADED_HOST_SUBAGENT"
}

/// A handoff block ends at the next peer or enclosing heading, which is any
/// Markdown heading from level one to level four.
fn closes_handoff_block(line: &str) -> bool {
    let line = line.trim_start();
    let level = line.bytes().take_while(|byte| *byte == b'#').count();
    (1..=4).contains(&level) && line[level..].starts_with(' ')
}

fn retry_ceiling(prompt: &str, task: &str) -> bool {
    let lines: Vec<&str> = prompt.lines().collect();
    let Some(status_start) = lines.iter().position(|line| line.trim() == "## Status") else {
        return false;
    };
    let status_end = lines[status_start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| status_start + 1 + offset)
        .unwrap_or(lines.len());
    let status = &lines[status_start + 1..status_end];
    let current_task = status
        .iter()
        .find_map(|line| line.trim().strip_prefix("Current Task:").map(str::trim));
    if current_task != Some(task) {
        return false;
    }
    let retry_ceiling_reached = ["Test Retry Count", "Review Retry Count"]
        .iter()
        .any(|name| {
            status.iter().find_map(|line| {
                line.trim()
                    .strip_prefix(&format!("{name}:"))
                    .and_then(|value| value.trim().parse::<u32>().ok())
            }) == Some(3)
        });
    if !retry_ceiling_reached {
        return false;
    }
    lines.iter().enumerate().any(|(index, line)| {
        let Some(_phase) = line
            .trim()
            .strip_prefix(&format!("#### Retry Handoff — {task} /"))
            .map(str::trim)
        else {
            return false;
        };
        let end = lines[index + 1..]
            .iter()
            .position(|next| closes_handoff_block(next))
            .map(|offset| index + 1 + offset)
            .unwrap_or(lines.len());
        let block = lines[index..end].join("\n");
        block.lines().any(|entry| {
            let entry = entry.trim();
            entry.eq_ignore_ascii_case("Status: OPEN")
                || entry.eq_ignore_ascii_case("- Status: OPEN")
        })
    })
}

fn annotate_host_dispatch_evidence(mut receipt: String, issues: &[HostDispatchIssue]) -> String {
    if !issues.is_empty() {
        if !receipt.is_empty() && !receipt.ends_with('\n') {
            receipt.push('\n');
        }
        receipt.push_str("host_dispatch_evidence: fail");
        for issue in issues {
            receipt.push_str(&format!(
                "\nhost_dispatch_evidence_issue: task={} phase={} reason={}",
                issue.task,
                issue.phase,
                issue.reason.as_str()
            ));
        }
    }
    receipt
}

fn classify(
    prompt_path: &Path,
    prompt: &str,
    repo: &Path,
    stop_at: Option<&str>,
    execution_digest: &str,
    execution_binding_sha256: &str,
) -> (HandbackTuple, String) {
    let executable_path = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .map(|path| binding_path_text(&path))
        .unwrap_or_default();
    let executable_sha256 = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
        .unwrap_or_default();
    let identity = BindingIdentity {
        prompt_hash: sha256(prompt_path).unwrap_or_default(),
        head: git_head(repo).unwrap_or_default(),
        executable_path,
        executable_sha256,
        execution_digest: execution_digest.to_string(),
        execution_binding_sha256: execution_binding_sha256.to_string(),
    };
    let goal_binding: GoalBindingResult = evaluate_goal_binding(prompt_path, prompt, repo);
    let checked = checked_task_ids(prompt);
    let unchecked = super::finalize_check::task_checkbox_projection(prompt).unchecked;
    let current = match current_task_value(prompt) {
        CurrentTaskValue::Active(x) => x,
        CurrentTaskValue::Cleared => "—".to_string(),
        CurrentTaskValue::Missing => "<missing>".to_string(),
    };
    let last = match &current[..] {
        "—" | "<missing>" => checked
            .iter()
            .next_back()
            .cloned()
            .unwrap_or_else(|| "none".to_string()),
        active => active.to_string(),
    };
    let task_for_action = unchecked
        .first()
        .cloned()
        .unwrap_or_else(|| "none".to_string());
    let all_tasks = checked
        .iter()
        .chain(unchecked.iter())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let host_evidence_issues = host_dispatch_evidence(prompt_path, prompt, repo);
    let degraded = degraded_phases(prompt_path, repo);
    let finish = |tuple, receipt| {
        let mut receipt = annotate_host_dispatch_evidence(receipt, &host_evidence_issues);
        if host_evidence_issues.is_empty() {
            for line in &degraded {
                receipt.push_str(&format!("\n{line}"));
            }
        }
        (tuple, receipt)
    };
    let stop_at_state = stop_at.map(|target| {
        if !task_id(target) || !all_tasks.contains(target) {
            StopAtState::Invalid
        } else if !checked.contains(target) {
            StopAtState::Pending
        } else if !convergence(prompt_path, prompt, repo, target)
            || !matches!(current_task_value(prompt), CurrentTaskValue::Cleared)
        {
            StopAtState::Stale
        } else {
            StopAtState::Reached
        }
    });
    if stop_at_state == Some(StopAtState::Reached) {
        return finish(
            ("stop-at", "none", true, NO_CONTINUE_ACTION).into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    if retry_ceiling(prompt, &last) {
        return finish(
            ("retry-ceiling", "none", true, NO_CONTINUE_ACTION).into(),
            format!(
                "prompt_sha256: {}\nhead: {}",
                identity.prompt_hash, identity.head
            ),
        );
    }
    for reason in HUMAN_REASONS {
        let phase = match reason {
            "security-protected-path" => "AUDIT",
            "goal-gaps-blocked" => "VERIFY",
            "head-drift" => "CONVERGE",
            "boundary-scope-decision" => "BOUNDARY",
            _ => "CONVERGE",
        };
        if valid_human(prompt, reason, &last, phase, &identity.head) {
            return finish(
                ("human-required", reason, true, NO_CONTINUE_ACTION).into(),
                binding_text(
                    repo,
                    prompt_path,
                    &identity,
                    prompt,
                    &unchecked,
                    &current,
                    &goal_binding,
                ),
            );
        }
    }
    if let (Some(target), Some(StopAtState::Invalid)) = (stop_at, stop_at_state) {
        return finish(
            (
                "continue",
                "none",
                false,
                format!("repair-stop-at-target {target}"),
            )
                .into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    if let (Some(target), Some(StopAtState::Stale)) = (stop_at, stop_at_state) {
        return finish(
            (
                "continue",
                "none",
                false,
                format!("repair-stop-at-convergence {target}"),
            )
                .into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    if !unchecked.is_empty() {
        let action = if task_for_action == "none" {
            RUN_GOAL_BACKWARD_VERIFICATION.to_string()
        } else if let (Some(target), Some(StopAtState::Pending)) = (stop_at, stop_at_state) {
            format!("/gal pipeline <prompt> from {task_for_action} stop-at {target}")
        } else {
            format!("/gal pipeline <prompt> from {task_for_action}")
        };
        return finish(
            ("continue", "none", false, action).into(),
            binding_text(
                repo,
                prompt_path,
                &identity,
                prompt,
                &unchecked,
                &current,
                &goal_binding,
            ),
        );
    }
    let bound_goal = goal_binding.passed()
        && host_evidence_issues.is_empty()
        && super::documentation_verification::terminal_checks(repo, prompt_path, prompt)
            .iter()
            .all(|check| check.state == CheckState::Pass);
    let decision = if bound_goal {
        "goal-verified"
    } else {
        "continue"
    };
    let action = if bound_goal {
        NO_CONTINUE_ACTION
    } else {
        RUN_GOAL_BACKWARD_VERIFICATION
    };
    finish(
        (decision, "none", bound_goal, action).into(),
        binding_text(
            repo,
            prompt_path,
            &identity,
            prompt,
            &unchecked,
            &current,
            &goal_binding,
        ),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopAtState {
    Invalid,
    Pending,
    Stale,
    Reached,
}

fn binding_text(
    repo: &Path,
    prompt_path: &Path,
    identity: &BindingIdentity,
    prompt: &str,
    unchecked: &[String],
    current: &str,
    goal_binding: &GoalBindingResult,
) -> String {
    let checked = checked_projection(prompt);
    let scope = match resolve_log_dir_override(repo, Some(prompt_path), None) {
        Ok(Some(path)) => path.to_string_lossy().to_string(),
        Ok(None) => "not-run".to_string(),
        Err(error) => format!("refused: {error}"),
    };
    let failed_predicates = goal_binding.failed_predicates();
    let failed_predicates = if failed_predicates.is_empty() {
        "none".to_string()
    } else {
        failed_predicates.join(",")
    };
    let plan_scope = prompt_path
        .file_name()
        .and_then(|x| x.to_str())
        .and_then(|x| x.strip_suffix(".prompt.md"))
        .unwrap_or("unknown");
    let coordinator = repo
        .join(".dev/pipeline")
        .join(plan_scope)
        .join("coordinator.json");
    let guarded = std::fs::read(&coordinator)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CoordinatorState>(&bytes).ok())
        .is_some_and(|state| {
            state
                .activation_digest
                .as_ref()
                .is_some_and(|digest| !digest.trim().is_empty())
        });
    let coordinator_fields = if guarded {
        format!(
            "plan_scope: {plan_scope}\ncoordinator_path: {}\n",
            std::fs::canonicalize(&coordinator)
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default()
        )
    } else {
        String::new()
    };
    format!(
        "binding_scope: {}\n{}execution_digest: {}\nexecution_binding_sha256: {}\nprompt_path: {}\nprompt_sha256: {}\nhead: {}\nchecked_tasks: {checked}\nunchecked_tasks: {}\ncurrent_task: {current}\nevidence_path: {scope}\nexecutable_path: {}\nexecutable_sha256: {}\ngoal_binding: {}\ngoal_binding_failed_predicates: {failed_predicates}",
        if guarded {
            format!("coordinator:{plan_scope}")
        } else {
            "standalone".to_string()
        },
        coordinator_fields,
        identity.execution_digest,
        identity.execution_binding_sha256,
        prompt_path.display(),
        identity.prompt_hash,
        identity.head,
        unchecked.join(","),
        identity.executable_path,
        identity.executable_sha256,
        if goal_binding.passed() {
            "pass"
        } else {
            "fail"
        }
    )
}

/// The AUDIT decision of the task that the receipt judges: the stop-at target,
/// else the active task, else the last checked task.
fn handback_audit_line(prompt_path: &Path, prompt: &str, stop_at: Option<&str>) -> String {
    let checked = checked_task_ids(prompt);
    let unchecked = super::finalize_check::task_checkbox_projection(prompt).unchecked;
    let target = stop_at
        .filter(|target| checked.contains(*target) || unchecked.iter().any(|id| id == target))
        .map(str::to_owned)
        .or_else(|| match current_task_value(prompt) {
            CurrentTaskValue::Active(active) => Some(active),
            _ => checked.iter().next_back().cloned(),
        });
    target.map_or_else(String::new, |task| {
        audit_requirement_line(&prompt_audit_requirement(prompt_path, prompt, &task))
    })
}

/// How a produced handback decision ends the pipeline operation. `None` keeps it open.
/// `Some(None)` records completion, and `Some(Some(reason))` records a stop.
fn handback_termination(tuple: &HandbackTuple) -> Option<Option<&str>> {
    match tuple.decision.as_str() {
        "goal-verified" => Some(None),
        "human-required" => HUMAN_REASONS
            .contains(&tuple.reason.as_str())
            .then_some(Some(tuple.reason.as_str())),
        "retry-ceiling" | "stop-at" | "design-defect" | "gal-defect" => {
            Some(Some(tuple.decision.as_str()))
        }
        _ => None,
    }
}

fn valid_continue_action(decision: &str, action: &str) -> bool {
    if decision != "continue" {
        return action == NO_CONTINUE_ACTION;
    }
    if action == RUN_GOAL_BACKWARD_VERIFICATION {
        return true;
    }
    for prefix in ["repair-stop-at-target ", "repair-stop-at-convergence "] {
        if let Some(target) = action.strip_prefix(prefix) {
            return task_id(target);
        }
    }
    let Some(rest) = action.strip_prefix("/gal pipeline <prompt> from ") else {
        return false;
    };
    let parts = rest.split_whitespace().collect::<Vec<_>>();
    match parts.as_slice() {
        [task] => task_id(task),
        [task, "stop-at", target] => task_id(task) && task_id(target),
        _ => false,
    }
}

/// A coordinator stop (design-defect, format-repair or gal-defect) overrides
/// only an unauthorized `continue`.
fn design_stop_can_override(tuple: &HandbackTuple) -> bool {
    tuple.decision == "continue" && !tuple.voluntary_response_authorized
}

/// Closed reasons of the `gal-defect` decision.
pub(crate) const GAL_DEFECT_REASONS: [&str; 2] = ["format-repair-exhausted", "executor-failure"];

/// Map the prefix of a coordinator `Blocked` reason to its stop token. Both the
/// handback read and the usage stop reason mapping use this one table.
pub(crate) fn blocked_reason_stop_token(reason: &str) -> Option<&'static str> {
    if reason.starts_with("design-defect:") {
        Some("design-defect")
    } else if reason.starts_with("format-repair:") {
        Some("format-repair")
    } else if reason.starts_with("format-repair-exhausted:")
        || reason.starts_with("executor-failure:")
    {
        Some("gal-defect")
    } else {
        None
    }
}

/// The `gal-defect` reason of a coordinator `Blocked` reason, from the closed set.
fn gal_defect_reason(reason: &str) -> Option<&'static str> {
    let prefix = reason.split_once(':')?.0;
    GAL_DEFECT_REASONS
        .into_iter()
        .find(|known| *known == prefix)
}

/// The archive directory kind and phase that a coordinator stop points at.
fn stop_archive_kind(reason: &str) -> Option<(&'static str, &str)> {
    let (prefix, phase) = reason.split_once(':')?;
    let kind = match prefix {
        "format-repair" | "format-repair-exhausted" => "format-resend",
        "executor-failure" => "executor-redispatch",
        _ => return None,
    };
    Some((kind, phase))
}

/// Repo-relative archive directory of a coordinator stop:
/// `.dev/pipeline/<scope>/<task>/<kind>/<phase>/attempt-<n>`.
fn stop_archive_dir(scope: &str, task: &str, reason: &str, retry_attempt: u32) -> Option<String> {
    let (kind, phase) = stop_archive_kind(reason)?;
    Some(format!(
        ".dev/pipeline/{scope}/{task}/{kind}/{phase}/attempt-{}",
        retry_attempt.saturating_add(1)
    ))
}

/// The handback tuple of a coordinator stop.
fn coordinator_stop_tuple(reason: &str) -> Option<HandbackTuple> {
    match blocked_reason_stop_token(reason)? {
        "design-defect" => Some(
            (
                "design-defect",
                "same-premise-gate-repair",
                true,
                NO_CONTINUE_ACTION,
            )
                .into(),
        ),
        "format-repair" => Some(("format-repair", "none", false, NO_CONTINUE_ACTION).into()),
        "gal-defect" => Some(
            (
                "gal-defect",
                gal_defect_reason(reason)?,
                true,
                NO_CONTINUE_ACTION,
            )
                .into(),
        ),
        _ => None,
    }
}

/// Extra receipt lines of a coordinator stop: the archive directory, the
/// unknown safety state of `gal-defect`, and an open host attempt.
fn coordinator_stop_lines(
    repo: &Path,
    state: &CoordinatorState,
    decision: &str,
    reason: &str,
) -> String {
    if !matches!(decision, "format-repair" | "gal-defect") {
        return String::new();
    }
    let mut lines = String::new();
    let archive = stop_archive_dir(
        &state.plan_scope,
        &state.task_id,
        reason,
        state.retry.attempt,
    )
    .filter(|dir| repo.join(dir).is_dir())
    .unwrap_or_else(|| "none".into());
    lines.push_str(&format!("archive_dir: {archive}\n"));
    if decision == "gal-defect" {
        lines.push_str("safety_state: unknown\n");
    }
    if state.active_attempt.is_some() && state.has_pending_host_checkpoint() {
        lines.push_str("host_attempt: open\n");
    }
    lines
}

impl From<(&str, &str, bool, &str)> for HandbackTuple {
    fn from(value: (&str, &str, bool, &str)) -> Self {
        Self {
            decision: value.0.to_string(),
            reason: value.1.to_string(),
            voluntary_response_authorized: value.2,
            continue_action: value.3.to_string(),
        }
    }
}

impl From<(&str, &str, bool, String)> for HandbackTuple {
    fn from(value: (&str, &str, bool, String)) -> Self {
        Self {
            decision: value.0.to_string(),
            reason: value.1.to_string(),
            voluntary_response_authorized: value.2,
            continue_action: value.3,
        }
    }
}

fn render(
    tuple: &HandbackTuple,
    bindings: &str,
    action: Option<&str>,
    revision: Option<u64>,
    commit: Option<&str>,
) -> String {
    let fields = match revision {
        Some(revision) => format!(
            "coordinator_revision: {revision}\ncoordinator_commit: {}\ntyped_action: {}\n",
            commit.unwrap_or("none"),
            action.unwrap_or("none")
        ),
        None => String::new(),
    };
    format!(
        "# pipeline-handback-check receipt\n\ndecision: {}\nreason: {}\nvoluntary_response_authorized: {}\ncontinue_action: {}\nrepair_disposition: owner\nrepair_context: unavailable\nrepair_context_authority: none\n{}\n{}\n",
        tuple.decision,
        tuple.reason,
        tuple.voluntary_response_authorized,
        tuple.continue_action,
        fields,
        bindings
    )
}

pub(crate) fn cmd_pipeline_handback_check(args: &[String]) -> ExitCode {
    let rest = args.iter().skip(1).cloned().collect::<Vec<_>>();
    let parsed = parse_args(&rest).ok();
    let repo = std::env::current_dir()
        .ok()
        .map(|cwd| resolve_worktree_root(&cwd));
    let mut observation = parsed.as_ref().zip(repo.as_ref()).and_then(|(parsed, repo)| {
        super::report_capture::PipelineObservation::start(repo, &parsed.prompt,
            serde_json::json!({"command":"pipeline-handback-check", "prompt":parsed.prompt, "receipt":parsed.receipt}))
    });
    let result = pipeline_handback_check(args, &mut observation);
    if let Some(observation) = observation {
        let receipt = parsed
            .as_ref()
            .and_then(|parsed| std::fs::read_to_string(&parsed.receipt).ok());
        observation.finish(result, serde_json::json!({"receipt_text":receipt,"outcome":if result == ExitCode::Success { "accepted" } else { "refused" }}));
    }
    if let (Some(parsed), Some(repo)) = (parsed.as_ref(), repo.as_ref()) {
        archive_final_handback(repo, &parsed.prompt, &parsed.receipt);
    }
    result
}

/// Archives the run that the receipt of this call ends. It runs after the last observation, so the
/// archive holds that receipt. A resumable decision archives nothing, and the decision keeps its
/// exit code whether or not the archive succeeds.
fn archive_final_handback(repo: &Path, prompt: &Path, receipt: &Path) {
    use super::report_capture::{
        archive_pipeline_terminal, latest_scope_run, record_pipeline_terminal,
        report_terminal_archive, ArchiveIdentity,
    };
    let Some(scope) = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
    else {
        return;
    };
    let scope_receipt = repo
        .join(".dev/pipeline")
        .join(scope)
        .join("pipeline-handback-check.receipt.md");
    // A call that wrote no receipt ends nothing.
    let Ok(written) = std::fs::canonicalize(receipt) else {
        return;
    };
    // Only the receipt at the scope path can end the run. The notice goes to standard output,
    // because a successful check with another receipt path keeps standard error empty.
    if std::fs::canonicalize(&scope_receipt).ok().as_ref() != Some(&written) {
        println!("pipeline archive skipped: receipt is not at the scope receipt path");
        return;
    }
    let Ok(text) = std::fs::read_to_string(written) else {
        return;
    };
    let Some(outcome) = text
        .lines()
        .find_map(|line| line.strip_prefix("decision: "))
        .filter(|decision| matches!(*decision, "goal-verified" | "design-defect"))
    else {
        return;
    };
    // A replayed receipt has no live preflight receipt: that run is already archived.
    let live = repo
        .join(".dev/pipeline")
        .join(scope)
        .join("preflight.receipt.md");
    if !live.is_file() {
        return;
    }
    let run = match latest_scope_run(repo, scope) {
        Ok(Some(run)) => run,
        Ok(None) => {
            println!("pipeline archive skipped: no run association at this scope");
            return;
        }
        Err(error) => {
            eprintln!("pipeline archive failed: {error}");
            eprintln!("retry: gal pipeline-handback-check {}", prompt.display());
            return;
        }
    };
    if let Err(error) = record_pipeline_terminal(repo, prompt, &run, outcome) {
        eprintln!("pipeline archive failed: {error}");
        eprintln!("run_id: {run}");
        eprintln!("retry: gal pipeline-handback-check {}", prompt.display());
        return;
    }
    let identity = ArchiveIdentity::Run(run);
    let result = archive_pipeline_terminal(repo, &identity);
    report_terminal_archive(prompt, &identity, result);
}

fn pipeline_handback_check(
    args: &[String],
    observation: &mut Option<super::report_capture::PipelineObservation>,
) -> ExitCode {
    let rest = args.iter().skip(1).cloned().collect::<Vec<_>>();
    let parsed = match parse_args(&rest) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("gal pipeline-handback-check: {e}");
            return if e.starts_with("receipt scope resolution:") {
                ExitCode::Error
            } else {
                ExitCode::Usage
            };
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(x) => x,
        Err(_) => return ExitCode::Error,
    };
    let repo = resolve_worktree_root(&cwd);
    let canonical = match canonical_prompt(&parsed.prompt, &cwd) {
        Ok(x) => x,
        Err(e) => {
            if let Err(remove_error) = std::fs::remove_file(&parsed.receipt) {
                if remove_error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!(
                        "gal pipeline-handback-check: failed to remove previous receipt: {remove_error}"
                    );
                    return ExitCode::Error;
                }
            }
            eprintln!("gal pipeline-handback-check: {e}");
            return ExitCode::Usage;
        }
    };
    if let Err(error) = std::fs::remove_file(&parsed.receipt) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("gal pipeline-handback-check: failed to remove previous receipt: {error}");
            return ExitCode::Error;
        }
    }
    let scope = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"));
    if let Some(scope) = scope {
        match replay_archived_handback(&repo, scope, &parsed.receipt) {
            Ok(false) => {}
            Ok(true) => return ExitCode::Success,
            Err(error) => {
                eprintln!("gal pipeline-handback-check: {error}");
                return ExitCode::Error;
            }
        }
    }
    let coordinator = scope.map(|scope| {
        repo.join(".dev/pipeline")
            .join(scope)
            .join("coordinator.json")
    });
    let coordinator_state = match coordinator.as_ref().filter(|path| path.exists()) {
        Some(path) => match std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CoordinatorState>(&bytes).ok())
        {
            Some(state) => Some(state),
            None => {
                eprintln!("gal pipeline-handback-check: coordinator malformed");
                return ExitCode::Error;
            }
        },
        None => None,
    };
    let guarded = coordinator_state.as_ref().is_some_and(|state| {
        state
            .activation_digest
            .as_ref()
            .is_some_and(|digest| !digest.trim().is_empty())
    });
    if guarded
        && coordinator_state
            .as_ref()
            .is_some_and(|state| state.profile != ContinuationProfile::CodexStopV1)
    {
        eprintln!("gal pipeline-handback-check: guarded coordinator profile mismatch");
        return ExitCode::Error;
    }
    let executable = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok());
    let executable_hash = executable
        .as_ref()
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
    let worktree = std::fs::canonicalize(&repo).ok();
    let execution_digest = if guarded {
        let binding = match coordinator_state
            .as_ref()
            .and_then(|state| state.execution_binding.as_ref())
        {
            Some(binding) => binding,
            None => {
                eprintln!("gal pipeline-handback-check: coordinator binding missing");
                return ExitCode::Error;
            }
        };
        let expected_scope = format!("coordinator:{}", scope.unwrap_or_default());
        let binding_matches = !(binding.binding_scope != expected_scope
            || Some(binding.executable_path.as_str())
                != executable
                    .as_ref()
                    .map(|path| binding_path_text(path))
                    .as_deref()
            || Some(binding.executable_sha256.as_str()) != executable_hash.as_deref()
            || Some(binding.worktree_root.as_str())
                != worktree
                    .as_ref()
                    .map(|path| binding_path_text(path))
                    .as_deref());
        if let Some(observation) = observation.as_mut() {
            observation.invariant("inv-authorization-binding", binding_matches);
        }
        if !binding_matches {
            eprintln!("gal pipeline-handback-check: coordinator execution identity mismatch");
            return ExitCode::Error;
        }
        match binding.digest() {
            Ok(digest) => digest,
            Err(_) => return ExitCode::Error,
        }
    } else {
        match (scope, executable_hash.as_deref()) {
            (Some(scope), Some(executable_hash)) => format!(
                "{:x}",
                Sha256::digest(format!("standalone:{scope}\n{executable_hash}").as_bytes())
            ),
            _ => {
                eprintln!("gal pipeline-handback-check: executable identity unavailable");
                return ExitCode::Error;
            }
        }
    };
    let binding_scope = if guarded {
        format!("coordinator:{}", scope.unwrap_or_default())
    } else {
        "standalone".to_string()
    };
    let execution_binding_sha256 =
        match super::finalize_check::receipt_envelope(Some(&binding_scope), Some(&canonical)) {
            Ok(envelope) => envelope.execution_binding_sha256,
            Err(error) => {
                eprintln!("gal pipeline-handback-check: {error}");
                return ExitCode::Error;
            }
        };
    let mut guarded_state = if guarded {
        let coordinator = coordinator.as_ref().expect("guarded coordinator path");
        let journal = coordinator.with_file_name("projection-journal.json");
        if journal.exists() {
            if let Err(error) = super::report_capture::recover_run_journal(&journal) {
                eprintln!(
                    "gal pipeline-handback-check: pending projection journal recovery failed: {error}"
                );
                return ExitCode::Error;
            }
        }
        let state: CoordinatorState = match std::fs::read(coordinator)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            Some(state) => state,
            None => return ExitCode::Error,
        };
        if state.profile == ContinuationProfile::CodexStopV1 {
            Some(state)
        } else {
            None
        }
    } else {
        None
    };
    if let (Some(state), Some(path)) = (guarded_state.as_mut(), coordinator.as_ref()) {
        let receipt_path = path.with_file_name("orchestrator-receipt.json");
        // Only a pending GoalBackward checkpoint consumes its receipt here.
        // Any other kind leaves the receipt on disk and the coordinator unwritten.
        let pending_goal_backward = state
            .checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.kind == CheckpointKind::GoalBackward);
        if receipt_path.exists() && pending_goal_backward {
            let receipt: CheckpointReceipt = match std::fs::read(&receipt_path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
            {
                Some(receipt) => receipt,
                None => return ExitCode::Error,
            };
            let current_head = match git_head(&repo) {
                Ok(head) => head,
                Err(_) => return ExitCode::Error,
            };
            if receipt.revision != state.revision
                || receipt.commit.as_deref() != Some(current_head.as_str())
            {
                if let Some(observation) = observation.as_mut() {
                    observation.invariant("inv-authorization-binding", false);
                }
                return ExitCode::Error;
            }
            // An unreadable prompt leaves AUDIT required.
            let prompt_text = std::fs::read_to_string(&canonical).unwrap_or_default();
            let consumed = super::documentation_verification::consume_audit_checkpoint(
                state,
                &repo,
                &prompt_text,
                receipt,
            );
            if let Some(observation) = observation.as_mut() {
                match &consumed {
                    Ok(_) => observation.invariant("inv-authorization-binding", true),
                    Err(
                        pipeline::coordinator::CoordinatorError::ReceiptBindingMismatch
                        | pipeline::coordinator::CoordinatorError::CheckpointMismatch,
                    ) => observation.invariant("inv-authorization-binding", false),
                    Err(pipeline::coordinator::CoordinatorError::InvalidTransition(_)) => {
                        observation.invariant("inv-allowed-edge", false)
                    }
                    _ => {}
                }
            }
            if consumed.is_err() {
                return ExitCode::Error;
            }
            let bytes = match serde_json::to_vec_pretty(state) {
                Ok(bytes) => bytes,
                Err(_) => return ExitCode::Error,
            };
            if super::pipeline_driver::atomic_write(path, &bytes).is_err()
                || std::fs::remove_file(&receipt_path).is_err()
            {
                return ExitCode::Error;
            }
        }
    }
    let prompt = match std::fs::read_to_string(&canonical) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("gal pipeline-handback-check: {e}");
            return ExitCode::Usage;
        }
    };
    let (mut tuple, bindings) = classify(
        &canonical,
        &prompt,
        &repo,
        parsed.stop_at.as_deref(),
        &execution_digest,
        &execution_binding_sha256,
    );
    let blocked_reason = guarded_state
        .as_ref()
        .and_then(|state| match &state.next_action {
            pipeline::coordinator::NextAction::Blocked { reason } => Some(reason.clone()),
            _ => None,
        });
    if let Some(stop) = blocked_reason.as_deref().and_then(coordinator_stop_tuple) {
        if design_stop_can_override(&tuple) {
            tuple = stop;
        }
    }
    let stop_lines = match (guarded_state.as_ref(), blocked_reason.as_deref()) {
        (Some(state), Some(reason)) => {
            coordinator_stop_lines(&repo, state, &tuple.decision, reason)
        }
        _ => String::new(),
    };
    let stop_lines = format!(
        "{stop_lines}{}",
        handback_audit_line(&canonical, &prompt, parsed.stop_at.as_deref())
    );
    if !DECISIONS.contains(&tuple.decision.as_str())
        || (tuple.voluntary_response_authorized && tuple.decision == "continue")
        || !valid_continue_action(&tuple.decision, &tuple.continue_action)
    {
        return ExitCode::Error;
    }
    if let Some(parent) = parsed.receipt.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let typed_action = guarded_state
        .as_ref()
        .and_then(|state| serde_json::to_string(&state.next_action).ok());
    let revision = guarded_state.as_ref().map(|state| state.revision);
    let commit = guarded_state
        .as_ref()
        .and_then(|state| state.checkpoint.as_ref())
        .and_then(|checkpoint| checkpoint.commit.as_deref());
    let mut receipt_tuple = tuple.clone();
    // The two new coordinator stops keep `continue_action: none` in the receipt.
    if let Some(action) = typed_action
        .as_deref()
        .filter(|_| !matches!(tuple.decision.as_str(), "format-repair" | "gal-defect"))
    {
        receipt_tuple.continue_action = action.to_string();
    }
    let raw = std::fs::read(&canonical).unwrap_or_default();
    let handback = render(
        &receipt_tuple,
        &bindings,
        typed_action.as_deref(),
        revision,
        commit,
    );
    let handback = handback.replacen(
        "repair_context_authority: none\n",
        &format!("repair_context_authority: none\n{stop_lines}"),
        1,
    );
    let handback = format!(
        "{}{}{}",
        handback,
        super::finalize_check::render_repair_dispositions_for_target(
            &[],
            "handback",
            "continuation",
            &canonical,
            &raw,
            None
        ),
        super::pipeline_driver::criterion_observations(&repo, &canonical, None)
    );
    if std::fs::write(&parsed.receipt, handback).is_err() {
        return ExitCode::Error;
    }
    // The produced decision ends legacy and guarded runs alike. No guarded driver step marks
    // completion, so this is where a verified goal ends a guarded run.
    if let (Some(observation), Some(stop)) = (observation.as_mut(), handback_termination(&tuple)) {
        observation.terminate_pipeline(stop);
    }
    // LegacyInteractive keeps its v1 authorization-based exit contract.
    // CodexStopV1 reports successful classification independently.
    if guarded_state.is_some() || tuple.voluntary_response_authorized {
        ExitCode::Success
    } else {
        ExitCode::Error
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_file_phase_covers_every_dispatch_phase() {
        use dispatch::stage::Phase;
        for phase in [
            Phase::Implement,
            Phase::Test,
            Phase::Audit,
            Phase::Investigate,
            Phase::FinalizeReview,
        ] {
            // Adding a variant breaks this exhaustive match until the list is updated.
            match phase {
                Phase::Implement
                | Phase::Test
                | Phase::Audit
                | Phase::Investigate
                | Phase::FinalizeReview => {}
            }
            let name = phase.as_str();
            assert!(super::dispatch_phase_names_longest_first().contains(&name));
            assert_eq!(
                super::log_file_phase(&format!("000001-000001-000001-task-{name}.log")),
                name
            );
            assert_eq!(
                super::log_file_phase(&format!("000001-000001-000001-task-{name}-codex.log")),
                name
            );
        }
        assert_eq!(super::dispatch_phase_names_longest_first().len(), 5);
        assert_eq!(super::log_file_phase("garbled.log"), "unknown");
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn pipeline_terminal_decisions() {
        let decided = |decision: &str, reason: &str| {
            let tuple = HandbackTuple::from((decision, reason, true, super::NO_CONTINUE_ACTION));
            super::handback_termination(&tuple).map(|stop| stop.map(str::to_owned))
        };
        assert_eq!(decided("goal-verified", "none"), Some(None));
        for reason in HUMAN_REASONS {
            assert_eq!(
                decided("human-required", reason),
                Some(Some(reason.to_owned()))
            );
        }
        assert_eq!(decided("human-required", "unverified"), None);
        for decision in ["retry-ceiling", "stop-at", "design-defect", "gal-defect"] {
            assert_eq!(
                decided(decision, "executor-failure"),
                Some(Some(decision.to_owned()))
            );
            assert!(super::super::usage::is_stop_reason(decision));
        }
        let open: Vec<_> = super::DECISIONS
            .into_iter()
            .filter(|decision| decided(decision, "head-drift").is_none())
            .collect();
        assert_eq!(open, ["continue", "format-repair"]);
    }

    #[test]
    fn coordinator_route_binding_recovers_persisted_attempt_digest() {
        let root = tempdir().unwrap();
        let digest = "a".repeat(64);
        std::fs::write(
            root.path().join("coordinator.json"),
            serde_json::json!({
                "task_id": "task-a",
                "phase": "implement",
                "last_verified_evidence": format!("implement-dispatch:Success;route_digest=sha256:{digest}")
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            super::coordinator_route_binding(root.path()),
            Some((
                "task-a".into(),
                "implement".into(),
                format!("sha256:{digest}")
            ))
        );
    }

    fn host_pin(
        mode: super::super::pipeline_preflight::DispatchMode,
    ) -> super::super::pipeline_preflight::PreflightPin {
        super::super::pipeline_preflight::PreflightPin {
            host: Some("codex".into()),
            dispatch_mode: mode,
            run_id: "fixture-run".into(),
        }
    }

    fn host_headers() -> BTreeMap<String, String> {
        [("executor", "host-subagent"), ("host", "codex")]
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }

    fn routed_headers() -> BTreeMap<String, String> {
        [("executor".to_string(), "codex".to_string())]
            .into_iter()
            .collect()
    }

    const ALL_PHASES: [dispatch::stage::Phase; 5] = [
        dispatch::stage::Phase::Implement,
        dispatch::stage::Phase::Test,
        dispatch::stage::Phase::Audit,
        dispatch::stage::Phase::Investigate,
        dispatch::stage::Phase::FinalizeReview,
    ];

    /// Dispatch turns an absent route into a host-subagent attempt when the
    /// routed pin names a host, so that host attempt is valid evidence.
    #[test]
    fn handback_host_resolves_absent_route_despite_raw_routed_pin() {
        let pin = host_pin(super::super::pipeline_preflight::DispatchMode::Routed);
        for phase in ALL_PHASES {
            assert!(attempt_matches_pin(&host_headers(), phase, Some(&pin)));
            assert!(!attempt_matches_pin(&host_headers(), phase, None));
        }
    }

    #[test]
    fn handback_routed_pin_rejects_host_attempts_that_do_not_match_the_pinned_host() {
        let pin = host_pin(super::super::pipeline_preflight::DispatchMode::Routed);
        let unpinned = super::super::pipeline_preflight::PreflightPin {
            host: None,
            ..host_pin(super::super::pipeline_preflight::DispatchMode::Routed)
        };
        for phase in ALL_PHASES {
            // A routed pin without a host cannot own a host attempt.
            assert!(!attempt_matches_pin(
                &host_headers(),
                phase,
                Some(&unpinned)
            ));
            // The host header must equal the pinned host.
            for host in [None, Some("claude"), Some("unknown")] {
                let mut headers = host_headers();
                headers.remove("host");
                if let Some(host) = host {
                    headers.insert("host".into(), host.into());
                }
                assert!(!attempt_matches_pin(&headers, phase, Some(&pin)));
            }
            // A host header on a routed executor contradicts the routed pin.
            let mut routed_with_host = routed_headers();
            routed_with_host.insert("host".into(), "codex".into());
            assert!(!attempt_matches_pin(&routed_with_host, phase, Some(&pin)));
            assert!(attempt_matches_pin(&routed_headers(), phase, Some(&pin)));
        }
    }

    #[test]
    fn handback_host_pin_accepts_routed_attempts_in_every_phase() {
        let requested = host_pin(super::super::pipeline_preflight::DispatchMode::HostSubagent);
        for phase in ALL_PHASES {
            assert!(attempt_matches_pin(
                &host_headers(),
                phase,
                Some(&requested)
            ));
            let mut routed_override = routed_headers();
            routed_override.insert("route_digest".into(), format!("sha256:{}", "a".repeat(64)));
            assert_eq!(
                attempt_matches_pin(&routed_override, phase, Some(&requested)),
                true,
                "routed attempt in {}",
                phase.as_str()
            );
            let mut malformed_override = routed_headers();
            malformed_override.insert("route_digest".into(), "sha256:bad".into());
            assert!(!attempt_matches_pin(
                &malformed_override,
                phase,
                Some(&requested)
            ));
            assert_eq!(
                attempt_matches_pin(&routed_headers(), phase, Some(&requested)),
                true,
                "configured routed attempt in {}",
                phase.as_str()
            );
            let mut other_host = host_headers();
            other_host.insert("host".into(), "claude".into());
            assert!(!attempt_matches_pin(&other_host, phase, Some(&requested)));
        }
        let finalize = dispatch::stage::Phase::FinalizeReview;
        let mut routed_with_host = routed_headers();
        routed_with_host.insert("host".into(), "codex".into());
        assert!(!attempt_matches_pin(
            &routed_with_host,
            finalize,
            Some(&requested)
        ));
        let mut host_executor_only = host_headers();
        host_executor_only.remove("host");
        assert!(!attempt_matches_pin(
            &host_executor_only,
            finalize,
            Some(&requested)
        ));
        assert!(!attempt_matches_pin(
            &BTreeMap::new(),
            finalize,
            Some(&requested)
        ));
    }

    #[test]
    fn handback_without_a_pin_accepts_only_routed_attempts() {
        for phase in ALL_PHASES {
            assert!(attempt_matches_pin(&routed_headers(), phase, None));
            assert!(!attempt_matches_pin(&host_headers(), phase, None));
            assert!(!attempt_matches_pin(&BTreeMap::new(), phase, None));
        }
    }

    #[test]
    fn phase_names_attribute_only_as_one_issue_token() {
        assert_eq!(attributable_phase("scaffold"), "scaffold");
        assert_eq!(attributable_phase("finalize-review"), "finalize-review");
        assert_eq!(attributable_phase(""), "unknown");
        for (name, token) in [
            ("two words", "two%20words"),
            ("phase=x", "phase%3Dx"),
            ("tab\tname", "tab%09name"),
            ("newline\nname", "newline%0Aname"),
            ("100%", "100%25"),
        ] {
            assert_eq!(attributable_phase(name), token, "{name:?}");
        }
    }

    #[test]
    fn handback_host_requires_exact_verification_independence_separately_from_review() {
        let valid =
            "Verification Independence: DEGRADED_HOST_SUBAGENT\nReview Independence: full\n";
        assert!(host_verification_independence(valid));
        for invalid in [
            "",
            "Review Independence: DEGRADED_HOST_SUBAGENT",
            "Verification Independence: full",
            "Verification Independence: DEGRADED_BUNDLED",
            "Verification Independence: DEGRADED_SAME_RUNTIME",
            "Verification Independence: DEGRADED_HOST_SUBAGENT extra",
        ] {
            assert!(!host_verification_independence(invalid));
        }
        assert!(!host_verification_independence(&format!("{valid}{valid}")));
    }

    #[test]
    fn handback_host_scan_rejects_failed_evidence_even_with_passing_convergence() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
        std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
        std::fs::write(&prompt_path, "fixture").unwrap();
        let scope = dir.path().join(".dev/pipeline/fixture");
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::write(
            scope.join("preflight.receipt.md"),
            "host: codex\ndispatch_mode: host-subagent\nrun_id: fixture-run\n",
        )
        .unwrap();
        let task = tid(1);
        let task_dir = scope.join(&task);
        std::fs::create_dir_all(&task_dir).unwrap();
        let log = task_dir.join(format!("000002-000001-000001-{task}-implement.log"));
        let valid_prompt = &format!(
            "Verification Independence: DEGRADED_HOST_SUBAGENT\nReview Independence: full\n## Tasks\n- [x] {task} — fixture\n"
        );
        std::fs::write(
            task_dir.join(format!("000001-000001-000001-{task}-implement.log")),
            format!("GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: completed\nattempt_id: routed-attempt\nsession_id: routed-session\n---STDOUT---\n"),
        )
        .unwrap();
        for terminal in [
            "completed",
            "started",
            "host-session-invalid",
            "model-tier-mismatch",
            "no-writeback",
        ] {
            std::fs::write(&log, format!("GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: {terminal}\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n")).unwrap();
            assert_eq!(
                host_dispatch_evidence(&prompt_path, valid_prompt, dir.path()).is_empty(),
                terminal == "completed",
                "{terminal}"
            );
            assert!(!host_dispatch_evidence(
                &prompt_path,
                &format!("Review Independence: full\n## Tasks\n- [x] {task} — fixture\n"),
                dir.path(),
            )
            .is_empty());
        }
        let valid_attempt = format!(
            "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: completed\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
        );
        for invalid_field in [
            "session_id: fixture-session\n",
            "actual_model: gpt-6.1-sol\n",
            "tier: standard\n",
            "model_tier_applied: yes\n",
        ] {
            std::fs::write(&log, valid_attempt.replace(invalid_field, "")).unwrap();
            assert!(
                !host_dispatch_evidence(&prompt_path, valid_prompt, dir.path()).is_empty(),
                "host completion missing {invalid_field:?} must fail closed"
            );
        }
        std::fs::write(&log, valid_attempt).unwrap();
        assert!(host_dispatch_evidence(&prompt_path, valid_prompt, dir.path()).is_empty());
        std::env::set_current_dir(original).unwrap();
    }

    #[test]
    fn handback_host_header_in_superseded_attempt_requires_pin() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let task = tid(1);
        let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
        std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
        std::fs::write(&prompt_path, "fixture").unwrap();
        let scope = dir.path().join(".dev/pipeline/fixture");
        let task_dir = scope.join(&task);
        std::fs::create_dir_all(&task_dir).unwrap();
        let first = task_dir.join(format!("000001-000001-000001-{task}-implement.log"));
        let latest = task_dir.join(format!("000002-000001-000001-{task}-implement.log"));
        std::fs::write(
            &first,
            format!("GAL-DISPATCH-LOG v1\nexecutor: codex\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: completed\nattempt_id: host-header-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"),
        )
        .unwrap();
        std::fs::write(
            &latest,
            format!("GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: completed\nattempt_id: routed-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"),
        )
        .unwrap();

        let passed = host_dispatch_evidence(
            &prompt_path,
            &format!("## Tasks\n- [x] {task} — fixture\n"),
            dir.path(),
        )
        .is_empty();
        std::env::set_current_dir(original).unwrap();
        assert!(
            !passed,
            "a retained host header must require a pin even when the latest attempt is routed"
        );
    }

    #[test]
    fn host_evidence_issue_set_is_independent_of_directory_order() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        let attempt = |executor: &str, host: &str, task: &str| {
            format!(
                "GAL-DISPATCH-LOG v1\nexecutor: {executor}\n{host}task_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: completed\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
            )
        };
        // Directory listings are usually name-ordered, so placing the host task
        // first and then last covers both visiting orders.
        for host_position in [1, 3] {
            let dir = tempdir().unwrap();
            std::env::set_current_dir(dir.path()).unwrap();
            let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
            std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
            std::fs::write(&prompt_path, "fixture").unwrap();
            let scope = dir.path().join(".dev/pipeline/fixture");
            for number in 1..=3 {
                let task = tid(number);
                std::fs::create_dir_all(scope.join(&task)).unwrap();
                let log = if number == host_position {
                    attempt("host-subagent", "host: codex\n", &task)
                } else {
                    attempt("codex", "", &task)
                };
                std::fs::write(
                    scope
                        .join(&task)
                        .join(format!("000001-000001-000001-{task}-implement.log")),
                    log,
                )
                .unwrap();
            }
            let declared: String = (1..=3)
                .map(|number| format!("- [x] {} — fixture\n", tid(number)))
                .collect();
            let issues =
                host_dispatch_evidence(&prompt_path, &format!("## Tasks\n{declared}"), dir.path());
            std::env::set_current_dir(&original).unwrap();
            assert_eq!(
                issues,
                vec![host_issue(
                    &tid(host_position),
                    "implement",
                    HostDispatchReason::ModeMismatch
                )],
                "host task at position {host_position}"
            );
        }
    }

    // Task ids are composed at runtime, never written as digit literals in source
    // (a stale `T-<digits>` literal is just dead data; the naming gate enforces this).
    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    fn tuple(decision: &str, reason: &str, authorized: bool, action: &str) -> HandbackTuple {
        (decision, reason, authorized, action).into()
    }

    #[test]
    fn design_stop_preserves_safety_and_completion_decisions() {
        for decision in [
            "human-required",
            "retry-ceiling",
            "stop-at",
            "goal-verified",
        ] {
            assert!(
                !design_stop_can_override(&tuple(decision, "existing", true, NO_CONTINUE_ACTION)),
                "design stop must preserve {decision}"
            );
        }
        assert!(design_stop_can_override(&tuple(
            "continue",
            "none",
            false,
            RUN_GOAL_BACKWARD_VERIFICATION
        )));
    }

    fn prompt(tasks: &str, status: &str, extra: &str) -> String {
        format!("# fixture\n\n## Tasks\n{tasks}\n\n## Status\nCurrent Task: {status}\n\n{extra}\n")
    }

    fn prompt_file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempdir().expect("fixture directory");
        let path = dir.path().join("fixture.prompt.md");
        std::fs::write(&path, text).expect("fixture prompt");
        (dir, path)
    }

    fn host_evidence_fixture(root: &Path, task: &str, phase: &str, terminal_state: &str) {
        let scope = root.join(".dev/pipeline/fixture");
        std::fs::create_dir_all(scope.join(task)).unwrap();
        std::fs::write(
            scope.join("preflight.receipt.md"),
            "host: codex\ndispatch_mode: host-subagent\nrun_id: fixture-run\n",
        )
        .unwrap();
        let log = scope
            .join(task)
            .join(format!("000001-000001-000001-{task}-{phase}.log"));
        std::fs::write(
            log,
            format!(
                "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: {phase}\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: {terminal_state}\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
            ),
        )
        .unwrap();
    }

    fn bound_goal_receipt(prompt_path: &Path, prompt: &str, head: &str) -> String {
        format!(
            "prompt_path: {}\nprompt_sha256: {:x}\nhead: {head}\nchecked_tasks: {}\ncurrent_task: —\nmust_have_1: expected\ncommand: cargo test -p gal-cli pipeline_handback_check\nverdict: VERIFIED\n",
            prompt_path.to_string_lossy().replace('\\', "/"),
            Sha256::digest(prompt.as_bytes()),
            checked_projection(prompt)
        )
    }

    fn initialize_fixture_repo(root: &Path) {
        for args in [
            vec!["init", "--quiet"],
            vec!["config", "user.email", "fixture@example.invalid"],
            vec!["config", "user.name", "Fixture"],
            vec!["commit", "--quiet", "--allow-empty", "-m", "fixture"],
        ] {
            assert!(std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
    }

    /// Reads the test repository's HEAD through the process CWD. Every caller
    /// must already hold the binary-wide `ENV_GUARD` for its whole body, since
    /// the code under test resolves the repo from the CWD too — taking the lock
    /// here instead would leave that second read unprotected, and would
    /// deadlock against a caller that already holds it.
    fn current_head() -> String {
        git_head(Path::new(".")).expect("test repository HEAD")
    }

    fn handback(reason: &str, task: &str, phase: &str, head: &str) -> String {
        let drift = if reason == "head-drift" {
            format!(
                "Baseline HEAD: {}\nObserved HEAD: {head}\n",
                "0123456789abcdef0123456789abcdef01234567"
            )
        } else {
            String::new()
        };
        format!(
            "#### Human Handback — {reason}\nStatus: OPEN\nReason: {reason}\nTask: {task}\nPhase: {phase}\nProducer: {}\nProducer state: blocked\nNext human step: await the required decision\nWhat to check: the blocked task output\nExpected result: the output matches the task goal\nPass/fail rule: pass when every goal item is met\nGit HEAD: {head}\n{drift}",
            expected_producer(reason)
        )
    }

    #[test]
    fn pipeline_handback_check_table_covers_all_decisions_reasons_and_collisions() {
        // The code under test resolves the repo from the process CWD, so this
        // test must hold the binary-wide lock every CWD-mutating test takes.
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let head = current_head();
        let (t1, t2, t99) = (tid(1), tid(2), tid(99));
        let checked = format!("- [x] {t1} — complete *({head})*");
        let unchecked = format!("- [x] {t1} — complete *({head})*\n- [ ] {t2} — pending");

        let mut cases: Vec<(&str, HandbackTuple)> = vec![
            (
                "T1 checked/T2 unchecked",
                tuple(
                    "continue",
                    "none",
                    false,
                    &format!("/gal pipeline <prompt> from {t2}"),
                ),
            ),
            (
                "all checked without goal",
                tuple("continue", "none", false, RUN_GOAL_BACKWARD_VERIFICATION),
            ),
            (
                "retry below ceiling",
                tuple("continue", "none", false, RUN_GOAL_BACKWARD_VERIFICATION),
            ),
            (
                "retry at ceiling",
                tuple("retry-ceiling", "none", true, NO_CONTINUE_ACTION),
            ),
            (
                "fresh bound goal",
                tuple("goal-verified", "none", true, NO_CONTINUE_ACTION),
            ),
            (
                "proven stop-at",
                tuple("stop-at", "none", true, NO_CONTINUE_ACTION),
            ),
            (
                "stop-at nonexistent",
                tuple(
                    "continue",
                    "none",
                    false,
                    &format!("repair-stop-at-target {t99}"),
                ),
            ),
            (
                "stop-at unchecked",
                tuple(
                    "continue",
                    "none",
                    false,
                    &format!("/gal pipeline <prompt> from {t2} stop-at {t2}"),
                ),
            ),
            (
                "stop-at wrong target",
                tuple(
                    "continue",
                    "none",
                    false,
                    &format!("/gal pipeline <prompt> from {t2} stop-at {t2}"),
                ),
            ),
            (
                "stop-at stale convergence",
                tuple(
                    "continue",
                    "none",
                    false,
                    &format!("repair-stop-at-convergence {t1}"),
                ),
            ),
        ];

        for reason in HUMAN_REASONS {
            cases.push((
                reason,
                tuple("human-required", reason, true, NO_CONTINUE_ACTION),
            ));
        }

        for collision in [
            "human handback missing",
            "human handback duplicate",
            "human handback wrong reason",
            "human handback wrong task",
            "human handback wrong phase",
            "human handback stale HEAD",
            "head-drift missing baseline",
            "head-drift equal baseline",
            "foreign goal",
            "earlier HEAD goal",
            "changed prompt goal",
            "malformed goal",
            "forged VERIFIED prose",
            "incomplete phase evidence",
            "invented interruption marker",
            "malformed pin evidence",
        ] {
            cases.push((
                collision,
                tuple("continue", "none", false, RUN_GOAL_BACKWARD_VERIFICATION),
            ));
        }

        cases.push((
            "design-defect stop",
            tuple(
                "design-defect",
                "same-premise-gate-repair",
                true,
                NO_CONTINUE_ACTION,
            ),
        ));
        cases.push((
            "format-repair stop",
            tuple("format-repair", "none", false, NO_CONTINUE_ACTION),
        ));
        cases.push((
            "gal-defect stop",
            tuple("gal-defect", "executor-failure", true, NO_CONTINUE_ACTION),
        ));
        assert_eq!(cases.len(), 35, "fixture inventory changed without review");
        assert!(DECISIONS.iter().all(|decision| {
            cases
                .iter()
                .any(|(_, expected)| expected.decision == *decision)
        }));

        let (dir, path) = prompt_file(&prompt(&unchecked, "—", ""));
        let (actual, _) = classify(
            &path,
            &std::fs::read_to_string(&path).unwrap(),
            Path::new("."),
            None,
            "",
            "",
        );
        assert_eq!(actual, cases[0].1, "case: {}", cases[0].0);
        drop(dir);

        let (dir, path) = prompt_file(&prompt(&checked, "—", ""));
        let text = std::fs::read_to_string(&path).unwrap();
        let (actual, _) = classify(&path, &text, Path::new("."), None, "", "");
        assert_eq!(actual, cases[1].1, "case: {}", cases[1].0);
        drop(dir);

        let retry =
            format!("Test Retry Count: 3\n#### Retry Handoff — {t1} / IMPLEMENT\nStatus: OPEN\n");
        let (dir, path) = prompt_file(&prompt(&checked, &t1, &retry));
        let text = std::fs::read_to_string(&path).unwrap();
        let (actual, _) = classify(&path, &text, Path::new("."), None, "", "");
        assert_eq!(actual, cases[3].1, "case: {}", cases[3].0);
        drop(dir);

        for (index, reason) in HUMAN_REASONS.iter().enumerate() {
            let phase = match *reason {
                "security-protected-path" => "AUDIT",
                "goal-gaps-blocked" => "VERIFY",
                "head-drift" => "CONVERGE",
                "boundary-scope-decision" => "BOUNDARY",
                _ => "CONVERGE",
            };
            let text = prompt(&checked, "—", &handback(reason, &t1, phase, &head));
            let (dir, path) = prompt_file(&text);
            let (actual, _) = classify(&path, &text, Path::new("."), None, "", "");
            assert_eq!(actual, cases[10 + index].1, "case: {}", cases[10 + index].0);
            drop(dir);
        }
    }

    struct HostPairsCwd(PathBuf);

    impl Drop for HostPairsCwd {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }

    #[test]
    fn host_evidence_pairs_preserve_human_and_unchecked_routing() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        let root = tempdir().unwrap();
        initialize_fixture_repo(root.path());
        std::env::set_current_dir(root.path()).unwrap();
        // Restores the directory before `root` is removed, also when an assertion
        // fails. A removed process directory breaks every later test.
        let _cwd = HostPairsCwd(original);
        // The command passes an absolute repository root.
        let repo = root.path();
        std::fs::create_dir_all(root.path().join(".dev/plans")).unwrap();
        let (t1, t2) = (tid(1), tid(2));
        let head = current_head();
        let tasks = format!("- [x] {t1}\n- [ ] {t2}");
        let handback_text = prompt(
            &tasks,
            "—",
            &format!(
                "{}\nVerification Independence: DEGRADED_HOST_SUBAGENT\n",
                handback("goal-gaps-blocked", &t1, "VERIFY", &head)
            ),
        );
        let prompt_path = root.path().join(".dev/plans/fixture.prompt.md");
        std::fs::write(&prompt_path, &handback_text).unwrap();

        host_evidence_fixture(root.path(), &t1, "implement", "completed");
        let passing = classify(&prompt_path, &handback_text, repo, None, "", "");
        assert_eq!(passing.0.decision, "human-required");
        assert_eq!(passing.0.continue_action, NO_CONTINUE_ACTION);
        assert!(!passing.1.contains("host_dispatch_evidence: fail"));

        host_evidence_fixture(root.path(), &t1, "implement", "started");
        let failing = classify(&prompt_path, &handback_text, repo, None, "", "");
        assert_eq!(failing.0, passing.0);
        assert_eq!(failing.0.continue_action, NO_CONTINUE_ACTION);
        assert!(failing.1.contains("host_dispatch_evidence: fail"));

        let unchecked_text = prompt(
            &tasks,
            "—",
            "Verification Independence: DEGRADED_HOST_SUBAGENT\n",
        );
        std::fs::write(&prompt_path, &unchecked_text).unwrap();
        host_evidence_fixture(root.path(), &t1, "implement", "completed");
        let passing = classify(&prompt_path, &unchecked_text, repo, None, "", "");
        assert_eq!(passing.0.decision, "continue");
        assert_eq!(
            passing.0.continue_action,
            format!("/gal pipeline <prompt> from {t2}")
        );
        assert!(!passing.1.contains("host_dispatch_evidence: fail"));

        host_evidence_fixture(root.path(), &t1, "implement", "started");
        let failing = classify(&prompt_path, &unchecked_text, repo, None, "", "");
        assert_eq!(failing.0, passing.0);
        assert_eq!(failing.0.continue_action, passing.0.continue_action);
        assert!(!failing
            .0
            .continue_action
            .contains(RUN_GOAL_BACKWARD_VERIFICATION));
        assert!(failing.1.contains("host_dispatch_evidence: fail"));
    }

    #[test]
    fn failed_host_evidence_blocks_fresh_goal_and_annotates_terminal_receipts() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        let root = tempdir().unwrap();
        initialize_fixture_repo(root.path());
        std::env::set_current_dir(root.path()).unwrap();
        std::fs::create_dir_all(root.path().join(".dev/plans")).unwrap();
        let task = tid(1);
        let head = current_head();
        let tasks = format!("- [x] {task}");
        let goal_text = prompt(
            &tasks,
            "—",
            "Verification Independence: DEGRADED_HOST_SUBAGENT\n",
        );
        let prompt_path = root.path().join(".dev/plans/fixture.prompt.md");
        std::fs::write(&prompt_path, &goal_text).unwrap();
        let scope = root.path().join(".dev/pipeline/fixture");
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::write(
            scope.join("goal-verification.receipt.md"),
            bound_goal_receipt(&prompt_path, &goal_text, &head),
        )
        .unwrap();

        host_evidence_fixture(root.path(), &task, "implement", "completed");
        assert!(host_dispatch_evidence(
            &prompt_path,
            &format!(
                "Verification Independence: DEGRADED_HOST_SUBAGENT\n## Tasks\n- [x] {task} — fixture\n"
            ),
            root.path()
        )
        .is_empty());
        host_evidence_fixture(root.path(), &task, "implement", "started");
        let (tuple, receipt) = classify(&prompt_path, &goal_text, Path::new("."), None, "", "");
        assert_eq!(tuple.decision, "continue");
        assert_eq!(tuple.continue_action, RUN_GOAL_BACKWARD_VERIFICATION);
        assert_ne!(tuple.decision, "goal-verified");
        assert!(receipt.contains("host_dispatch_evidence: fail"));

        let retry =
            format!("Test Retry Count: 3\n#### Retry Handoff — {task} / IMPLEMENT\nStatus: OPEN\n");
        let retry_text = prompt(&tasks, &task, &retry);
        std::fs::write(&prompt_path, &retry_text).unwrap();
        let (retry_tuple, retry_receipt) =
            classify(&prompt_path, &retry_text, Path::new("."), None, "", "");
        assert_eq!(retry_tuple.decision, "retry-ceiling");
        assert!(retry_receipt.contains("host_dispatch_evidence: fail"));

        let stop_at_text = prompt(&format!("- [x] {task} — complete *({head})*"), "—", "");
        std::fs::write(&prompt_path, &stop_at_text).unwrap();
        std::fs::write(root.path().join(".dev/plans/fixture.md"), &stop_at_text).unwrap();
        for phase in ["implement", "test", "audit"] {
            host_evidence_fixture(root.path(), &task, phase, "completed");
        }
        std::fs::write(scope.join("preflight.receipt.md"), "invalid pin\n").unwrap();
        let surface = check_three_surface_and_task(&task, &prompt_path, &stop_at_text, root.path());
        assert_eq!(surface.state, CheckState::Pass, "{}", surface.summary);
        assert_eq!(
            check_task_commit(&task, &stop_at_text, root.path()).state,
            CheckState::Pass
        );
        assert_eq!(
            check_cursor_cleared(&task, &stop_at_text).state,
            CheckState::Pass
        );
        assert!(convergence(&prompt_path, &stop_at_text, root.path(), &task));
        let (stop_tuple, stop_receipt) = classify(
            &prompt_path,
            &stop_at_text,
            root.path(),
            Some(&task),
            "",
            "",
        );
        assert_eq!(stop_tuple.decision, "stop-at");
        assert!(stop_receipt.contains("host_dispatch_evidence: fail"));
        std::env::set_current_dir(original).unwrap();
    }

    #[test]
    fn human_handback_collisions_fail_closed() {
        // The code under test resolves the repo from the process CWD, so this
        // test must hold the binary-wide lock every CWD-mutating test takes.
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let head = current_head();
        let (t1, t2) = (tid(1), tid(2));
        let valid = handback("goal-gaps-blocked", &t1, "VERIFY", &head);
        assert!(valid_human(
            &valid,
            "goal-gaps-blocked",
            &t1,
            "VERIFY",
            &head
        ));
        assert!(!valid_human("", "goal-gaps-blocked", &t1, "VERIFY", &head));
        assert!(!valid_human(
            &format!("{valid}\n{valid}"),
            "goal-gaps-blocked",
            &t1,
            "VERIFY",
            &head
        ));
        let resolved = valid.replace("Status: OPEN", "Status: RESOLVED");
        assert!(valid_human(
            &format!("{resolved}\n{valid}"),
            "goal-gaps-blocked",
            &t1,
            "VERIFY",
            &head
        ));
        assert!(!valid_human(
            &valid.replace(
                "Reason: goal-gaps-blocked",
                "Reason: security-protected-path"
            ),
            "goal-gaps-blocked",
            &t1,
            "VERIFY",
            &head
        ));
        assert!(!valid_human(
            &valid,
            "goal-gaps-blocked",
            &t2,
            "VERIFY",
            &head
        ));
        assert!(!valid_human(
            &valid,
            "goal-gaps-blocked",
            &t1,
            "AUDIT",
            &head
        ));
        assert!(!valid_human(
            &valid,
            "goal-gaps-blocked",
            &t1,
            "VERIFY",
            "0".repeat(40).as_str()
        ));
    }

    #[test]
    fn unified_prompt_size_handback_accepts_the_reason_from_pipeline_at_converge() {
        let task = format!("T-{:02}", 1);
        let head = "0".repeat(40);
        let block = |producer: &str, phase: &str| {
            format!(
                "#### Human Handback — {PROMPT_SIZE_REASON}\n\n\
- Status: OPEN\n\
- Reason: {PROMPT_SIZE_REASON}\n\
- Task: {task}\n\
- Phase: {phase}\n\
- Producer: {producer}\n\
- Producer state: blocked\n\
- Git HEAD: {head}\n\
- Next human step: shrink the prompt\n\
- What to check: prompt size\n\
- Expected result: at most the runtime limit\n\
- Pass/fail rule: pass only at or under the limit\n"
            )
        };
        assert_eq!(PROMPT_SIZE_REASON, "prompt-size-exceeded");
        assert!(HUMAN_REASONS.contains(&PROMPT_SIZE_REASON));
        assert_eq!(expected_producer(PROMPT_SIZE_REASON), "PIPELINE");
        let accepts = |producer: &str, phase: &str| {
            valid_human(
                &block(producer, phase),
                PROMPT_SIZE_REASON,
                &task,
                "CONVERGE",
                &head,
            )
        };
        assert!(accepts("PIPELINE", "CONVERGE"));
        assert!(!accepts("CONVERGE", "CONVERGE"));
        assert!(!accepts("PIPELINE", "AUDIT"));
    }

    #[test]
    fn human_handback_parser_accepts_contract_bullets() {
        let task = format!("T-{:02}", 1);
        let head = "0".repeat(40);
        let prompt = format!(
            "#### Human Handback — convergence-human-repair\n\n\
- Status: OPEN\n\
- Reason: convergence-human-repair\n\
- Task: {task}\n\
- Phase: CONVERGE\n\
- Producer: CONVERGE\n\
- Producer state: blocked\n\
- Git HEAD: {head}\n\
- Next human step: inspect output\n\
- What to check: preserved task diff\n\
- Expected result: explicit owner decision\n\
- Pass/fail rule: pass only when accepted\n"
        );
        assert!(valid_human(
            &prompt,
            "convergence-human-repair",
            &task,
            "CONVERGE",
            &head,
        ));
    }

    #[test]
    fn retry_ceiling_open_status_ignores_ascii_case_and_needs_the_current_task() {
        let task = tid(9);
        let text = |current: &str, status: &str| {
            prompt(
                &format!("- [ ] {task}"),
                current,
                &format!("Test Retry Count: 3\n#### Retry Handoff — {task} / TEST\n{status}\n"),
            )
        };
        for status in [
            "Status: OPEN",
            "- Status: OPEN",
            "status: open",
            "- STATUS: Open",
        ] {
            assert!(retry_ceiling(&text(&task, status), &task), "{status}");
        }
        for status in ["Status: RESOLVED", "Status: OPENED", "- Status:"] {
            assert!(!retry_ceiling(&text(&task, status), &task), "{status}");
        }
        // A cleared cursor never names the task, so it never triggers the rule.
        assert!(!retry_ceiling(&text("—", "Status: OPEN"), &task));
    }

    #[test]
    fn tp_04_binding_evidence_stays_at_scope_root() {
        let workdir = Path::new("/repo");
        let prompt = Path::new(".dev/plans/fix-foo.prompt.md");
        assert_eq!(
            resolve_log_dir_override(workdir, Some(prompt), None).unwrap(),
            Some(PathBuf::from("/repo/.dev/pipeline/fix-foo"))
        );
    }

    #[test]
    fn host_dispatch_issue_receipt_lines_are_sorted_and_keep_summary() {
        let mut issues = vec![
            host_issue("task-b", "test", HostDispatchReason::NotCompleted),
            host_issue(
                "task-a",
                "test",
                HostDispatchReason::NoWritebackWithoutWitness,
            ),
            host_issue("task-a", "implement", HostDispatchReason::MalformedLog),
            host_issue("task-a", "implement", HostDispatchReason::ModeMismatch),
            host_issue("task-a", "audit", HostDispatchReason::ExecutorMismatch),
            host_issue(
                "unknown",
                "unknown",
                HostDispatchReason::UnreadableLogDirectory,
            ),
            host_issue("task-a", "implement", HostDispatchReason::ModeMismatch),
        ];
        // The production sort orders by reason text, not by enum declaration order.
        sort_host_issues(&mut issues);
        assert_eq!(issues.len(), 6, "an exact repeat is dropped");
        let receipt = annotate_host_dispatch_evidence("receipt".into(), &issues);
        assert!(receipt.starts_with("receipt\nhost_dispatch_evidence: fail\n"));
        assert!(receipt.contains("host_dispatch_evidence_issue: task=task-a phase=audit reason=executor-mismatch\nhost_dispatch_evidence_issue: task=task-a phase=implement reason=malformed-log\nhost_dispatch_evidence_issue: task=task-a phase=implement reason=mode-mismatch\nhost_dispatch_evidence_issue: task=task-a phase=test reason=no-writeback-without-witness\nhost_dispatch_evidence_issue: task=task-b phase=test reason=not-completed\nhost_dispatch_evidence_issue: task=unknown phase=unknown reason=unreadable-log-directory"));
        assert_eq!(
            annotate_host_dispatch_evidence("receipt".into(), &[]),
            "receipt"
        );
    }

    #[test]
    fn terminal_decisions_emit_no_continue_action() {
        for decision in [
            "goal-verified",
            "human-required",
            "retry-ceiling",
            "stop-at",
        ] {
            let tuple = tuple(decision, "none", true, NO_CONTINUE_ACTION);
            assert_eq!(
                tuple.continue_action, NO_CONTINUE_ACTION,
                "decision: {decision}"
            );
            assert!(annotate_host_dispatch_evidence(
                "receipt".into(),
                &[host_issue(
                    "unknown",
                    "unknown",
                    HostDispatchReason::ModeMismatch
                )]
            )
            .contains("host_dispatch_evidence: fail"));
        }
    }

    #[test]
    fn terminal_decisions_reject_executable_continue_actions() {
        let t1 = tid(1);
        for decision in [
            "goal-verified",
            "human-required",
            "retry-ceiling",
            "stop-at",
        ] {
            assert!(!valid_continue_action(
                decision,
                RUN_GOAL_BACKWARD_VERIFICATION
            ));
            assert!(!valid_continue_action(
                decision,
                &format!("/gal pipeline <prompt> from {t1}")
            ));
            assert!(valid_continue_action(decision, NO_CONTINUE_ACTION));
        }
    }

    #[test]
    fn decisions_are_ordered() {
        assert_eq!(
            DECISIONS,
            [
                "continue",
                "goal-verified",
                "design-defect",
                "format-repair",
                "gal-defect",
                "human-required",
                "retry-ceiling",
                "stop-at",
            ]
        );
    }

    #[test]
    fn command_removes_stale_receipt_before_rejection_or_prompt_resolution() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().expect("current directory");
        let fixture = tempdir().expect("fixture directory");
        std::env::set_current_dir(fixture.path()).expect("fixture cwd");

        let prompt_path = fixture.path().join("fixture.prompt.md");
        let receipt = fixture.path().join("receipt.md");
        std::fs::write(&prompt_path, prompt(&format!("- [x] {}", tid(1)), "—", ""))
            .expect("fixture prompt");
        std::fs::write(&receipt, "stale").expect("stale receipt");
        assert_eq!(
            cmd_pipeline_handback_check(&[
                "pipeline-handback-check".into(),
                prompt_path.to_string_lossy().into_owned(),
                "--receipt".into(),
                receipt.to_string_lossy().into_owned(),
                "--stop-at".into(),
                "foo".into(),
            ]),
            ExitCode::Error
        );
        assert!(!receipt.exists());

        std::fs::write(&receipt, "stale").expect("stale receipt");
        let missing = fixture.path().join("missing.prompt.md");
        assert_eq!(
            cmd_pipeline_handback_check(&[
                "pipeline-handback-check".into(),
                missing.to_string_lossy().into_owned(),
                "--receipt".into(),
                receipt.to_string_lossy().into_owned(),
            ]),
            ExitCode::Usage
        );
        assert!(!receipt.exists());

        std::env::set_current_dir(original).expect("restore current directory");
        drop(fixture);
    }

    #[test]
    fn pending_stop_at_does_not_suppress_retry_or_human_handback() {
        // The code under test resolves the repo from the process CWD, so this
        // test must hold the binary-wide lock every CWD-mutating test takes.
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let head = current_head();
        let t1 = tid(1);
        let t2 = tid(2);
        let retry =
            format!("Test Retry Count: 3\n\n#### Retry Handoff — {t1} / IMPLEMENT\nStatus: OPEN\n");
        let (dir, path) = prompt_file(&prompt(&format!("- [x] {t1}\n- [ ] {t2}"), &t1, &retry));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            classify(&path, &text, Path::new("."), Some(&t2), "", "")
                .0
                .decision,
            "retry-ceiling"
        );
        drop(dir);

        let handback = handback("goal-gaps-blocked", &t1, "VERIFY", &head);
        let (dir, path) = prompt_file(&prompt(&format!("- [x] {t1}\n- [ ] {t2}"), "—", &handback));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            classify(&path, &text, Path::new("."), Some(&t2), "", "")
                .0
                .decision,
            "human-required"
        );
        drop(dir);
    }

    #[test]
    fn continuation_actions_advance_preserve_stop_target_and_select_verification() {
        // The code under test resolves the repo from the process CWD, so this
        // test must hold the binary-wide lock every CWD-mutating test takes.
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let head = current_head();
        let (t1, t2, t99) = (tid(1), tid(2), tid(99));
        let tasks = format!("- [x] {t1} — complete *({head})*\n- [ ] {t2} — pending");
        let (dir, path) = prompt_file(&prompt(&tasks, "—", ""));
        let text = std::fs::read_to_string(&path).unwrap();

        let pending = classify(&path, &text, Path::new("."), Some(&t2), "", "").0;
        assert_eq!(pending.decision, "continue");
        assert_eq!(
            pending.continue_action,
            format!("/gal pipeline <prompt> from {t2} stop-at {t2}")
        );

        let invalid = classify(&path, &text, Path::new("."), Some(&t99), "", "").0;
        assert_eq!(
            invalid.continue_action,
            format!("repair-stop-at-target {t99}")
        );
        drop(dir);

        let (dir, path) = prompt_file(&prompt(&format!("- [x] {t1}"), "—", ""));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            classify(&path, &text, Path::new("."), None, "", "")
                .0
                .continue_action,
            RUN_GOAL_BACKWARD_VERIFICATION
        );
        assert_eq!(
            classify(&path, &text, Path::new("."), Some(&t1), "", "")
                .0
                .continue_action,
            format!("repair-stop-at-convergence {t1}")
        );
        drop(dir);
    }

    #[test]
    fn parser_and_binding_primitives_reject_malformed_or_foreign_records() {
        let (t1, t2) = (tid(1), tid(2));
        assert_eq!(
            parse_args(&[]).unwrap_err(),
            "pipeline-handback-check requires a <prompt> path"
        );
        assert_eq!(
            parse_args(&["--unknown".into(), "x.md".into()]).unwrap_err(),
            "unknown option '--unknown'"
        );
        assert!(task_id(&t1));
        assert!(!task_id("T-x"));
        assert!(valid_head("0123456789abcdef0123456789abcdef01234567"));
        assert!(!valid_head("foreign"));
        assert!(valid_continue_action(
            "continue",
            RUN_GOAL_BACKWARD_VERIFICATION
        ));
        assert!(valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {t1} stop-at {t2}")
        ));
        assert!(!valid_continue_action(
            "continue",
            &format!("gal.exe pipeline <prompt> from {t1} stop-at {t2}")
        ));
        assert!(!valid_continue_action(
            "continue",
            "gal.exe pipeline-handback-check <prompt>"
        ));
        assert_eq!(
            checked_projection(&format!("## Tasks\n- [x] {t2}\n- [x] {t1}")),
            format!("{t1},{t2}")
        );

        let record = parse_key_values(
            "prompt_path: foreign\nprompt_sha256: deadbeef\nhead: foreign\nverdict: VERIFIED\nevidence: advisory\ncommand: fake",
        );
        assert_ne!(value(&record, &["prompt_path"]), Some("current"));
        assert_eq!(value(&record, &["verdict"]), Some("VERIFIED"));
        assert_eq!(record.generic_evidence.len(), 1);
        assert!(!complete_must_haves(&record));
        assert_eq!(record.commands.len(), 1);

        let complete = parse_key_values("must_have_1: first\nmust_have_2: second");
        assert!(complete_must_haves(&complete));
        for malformed in [
            "must_have_2: gap",
            "must_have_1: first\nmust_have_1: duplicate",
            "must_have_x: malformed",
            "must_have_0: zero",
            "must_have_01: non-canonical",
            "MUST_HAVE_1: wrong-case",
            "must-have-1: wrong-separator",
            "must_have_1:",
        ] {
            assert!(
                !complete_must_haves(&parse_key_values(malformed)),
                "malformed must-have schema passed: {malformed}"
            );
        }
    }

    #[test]
    fn compatibility_pipeline_contract_generated_action_grammar_and_stop_at() {
        let task = tid(7);
        let generated = format!("/gal pipeline <prompt> from {task} stop-at {task}");
        assert!(valid_continue_action("continue", &generated));
        assert!(valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {task}")
        ));
        assert!(!valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {task} stop-at T-x")
        ));
        assert!(!valid_continue_action(
            "continue",
            &format!("/gal pipeline <prompt> from {task} --phase test")
        ));
    }

    #[test]
    fn goal_binding_predicate_projection_is_ordered() {
        let mut result = GoalBindingResult {
            prompt_path: true,
            prompt_hash: true,
            head: true,
            checked_task_projection: true,
            cursor: true,
            must_haves: true,
            commands: true,
            verdict: true,
        };
        assert_eq!(
            result.predicate_states().collect::<Vec<_>>(),
            vec![
                ("prompt-path", Some(true)),
                ("prompt-hash", Some(true)),
                ("head", Some(true)),
                ("checked-task-projection", Some(true)),
                ("cursor", Some(true)),
                ("must-haves", Some(true)),
                ("commands", Some(true)),
                ("verdict", Some(true)),
            ]
        );
        assert!(result.passed());
        assert!(result.failed_predicates().is_empty());

        result.prompt_hash = false;
        assert!(!result.passed());
        assert_eq!(result.failed_predicates(), vec!["prompt-hash"]);
    }

    /// A repository with one declared task, real required evidence published through the
    /// producer, and the process directory set to it for the whole test.
    struct ChainFixture {
        _guard: std::sync::MutexGuard<'static, ()>,
        dir: tempfile::TempDir,
        original: PathBuf,
        prompt_path: PathBuf,
        prompt_text: String,
    }

    impl Drop for ChainFixture {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.original);
        }
    }

    impl ChainFixture {
        fn new() -> Self {
            let guard = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let dir = tempdir().unwrap();
            let original = std::env::current_dir().unwrap();
            for args in [
                vec!["init", "-q"],
                vec!["config", "user.email", "fixture@example.invalid"],
                vec!["config", "user.name", "Fixture"],
                vec!["config", "commit.gpgsign", "false"],
            ] {
                assert!(std::process::Command::new("git")
                    .current_dir(dir.path())
                    .args(&args)
                    .status()
                    .unwrap()
                    .success());
            }
            let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
            std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
            let prompt_text = format!(
                "## Tasks\n- [x] {} — first\n- [x] {} — second\n",
                tid(1),
                tid(2)
            );
            std::fs::write(&prompt_path, &prompt_text).unwrap();
            std::env::set_current_dir(dir.path()).unwrap();
            let prompt_path = std::fs::canonicalize(prompt_path).unwrap();
            Self {
                _guard: guard,
                dir,
                original,
                prompt_path,
                prompt_text,
            }
        }

        fn scope_dir(&self) -> PathBuf {
            self.dir.path().join(".dev/pipeline/fixture")
        }

        fn publish_as(
            &self,
            kind: &str,
            id: &str,
            phase: &str,
            attempt: &str,
        ) -> Result<(), String> {
            use super::super::usage_capture as capture;
            let custody = super::super::pipeline_driver::OperationCustody::acquire(
                self.dir.path(),
                "fixture",
            )?;
            let scope = super::super::dispatch::required_scope(
                &custody,
                self.dir.path(),
                &self.prompt_path,
                kind,
                id,
                phase,
            )?;
            capture::publish_provider_attempt(
                &custody,
                &scope.key,
                &scope.facts,
                &scope.workdir,
                attempt,
                &capture::ProviderRoute {
                    resolved_mode: "routed".into(),
                    host_identity: None,
                    effective_route: None,
                    route_sha256: None,
                    reason: "configured-route".into(),
                },
            )
        }

        fn publish(&self, task: &str, attempt: &str) {
            self.publish_as("task", task, "implement", attempt).unwrap();
        }

        fn write_log(&self, task: &str, order: u32, attempt: &str, terminal: &str) -> PathBuf {
            let dir = self.scope_dir().join(task);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{order:06}-000001-000001-{task}-implement.log"));
            std::fs::write(
                &path,
                format!("GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: {terminal}\nattempt_id: {attempt}\nsession_id: fixture-session\n---STDOUT---\n"),
            )
            .unwrap();
            path
        }

        fn issues(&self) -> Vec<HostDispatchIssue> {
            host_dispatch_evidence(&self.prompt_path, &self.prompt_text, self.dir.path())
        }

        fn reasons(&self) -> Vec<(String, String, &'static str)> {
            self.issues()
                .into_iter()
                .map(|issue| (issue.task, issue.phase, issue.reason.as_str()))
                .collect()
        }
    }

    #[test]
    fn required_chain_keeps_a_newer_failed_or_missing_attempt_visible() {
        let fixture = ChainFixture::new();
        let task = tid(1);
        fixture.publish(&task, "attempt-a");
        fixture.write_log(&task, 1, "attempt-a", "completed");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        fixture.publish(&task, "attempt-b");
        let newest = fixture.write_log(&task, 2, "attempt-b", "started");
        assert!(fixture
            .reasons()
            .contains(&(task.clone(), "implement".into(), "not-completed")));
        std::fs::remove_file(&newest).unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(task.clone(), "implement".into(), "required-attempt-missing")],
            "a surviving older success must not hide the newer obligation"
        );
        std::fs::remove_dir_all(fixture.scope_dir().join(&task)).unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(task.clone(), "implement".into(), "required-attempt-missing")]
        );
        fixture.write_log(&task, 3, "attempt-b", "completed");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn duplicate_logs_for_one_required_attempt_are_refused() {
        let fixture = ChainFixture::new();
        let task = tid(1);
        fixture.publish(&task, "attempt-a");
        fixture.write_log(&task, 1, "attempt-a", "completed");
        fixture.write_log(&task, 2, "attempt-a", "completed");
        assert!(fixture
            .reasons()
            .contains(&(task, "implement".into(), "malformed-log")));
    }

    #[test]
    fn auxiliary_directories_form_no_task_but_dispatch_markers_do_not_pass() {
        let fixture = ChainFixture::new();
        let scope = fixture.scope_dir();
        for (dir, file) in [("goal-verification", "run.log"), ("test", "test.log")] {
            std::fs::create_dir_all(scope.join(dir)).unwrap();
            std::fs::write(
                scope.join(dir).join(file),
                "plain output, no dispatch header",
            )
            .unwrap();
        }
        std::fs::write(scope.join("goal-verification.receipt.md"), "receipt").unwrap();
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());

        let stray = tid(9);
        std::fs::create_dir_all(scope.join(&stray)).unwrap();
        std::fs::write(
            scope
                .join(&stray)
                .join(format!("000001-000001-000001-{stray}-implement.log")),
            "not a real log at all",
        )
        .unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(stray.clone(), "unknown".into(), "unexpected-dispatch-scope")]
        );
        std::fs::remove_dir_all(scope.join(&stray)).unwrap();
        std::fs::create_dir_all(scope.join("notes").join("host-attempts")).unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(
                "notes".into(),
                "unknown".into(),
                "unexpected-dispatch-scope"
            )]
        );
        // A declared task keeps the strict scanner.
        std::fs::remove_dir_all(scope.join("notes")).unwrap();
        let task = tid(1);
        std::fs::create_dir_all(scope.join(&task)).unwrap();
        std::fs::write(
            scope
                .join(&task)
                .join(format!("000001-000001-000001-{task}-implement.log")),
            "not a real log at all",
        )
        .unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(task, "implement".into(), "malformed-log")]
        );
    }

    #[test]
    fn chain_verification_refuses_gaps_forks_and_wrong_links() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let task = tid(1);
        fixture.publish(&task, "attempt-a");
        fixture.publish(&task, "attempt-b");
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        let worktree =
            capture::evidence_path_text(&std::fs::canonicalize(fixture.dir.path()).unwrap());
        let prompt = capture::evidence_path_text(&fixture.prompt_path);
        let run =
            capture::plan_evidence_run_id(&common, Path::new(&worktree), &fixture.prompt_path);
        let chains =
            capture::read_plan_chains(&store, &run, &worktree, &prompt, "fixture").unwrap();
        let events = chains[&(task.clone(), "implement".to_string())].clone();
        assert_eq!(events.len(), 4);
        capture::verify_chain(&events).unwrap();
        assert_eq!(
            capture::latest_required(&events)
                .unwrap()
                .0
                .attempt_id
                .as_deref(),
            Some("attempt-b")
        );
        let mutated = |change: &dyn Fn(&mut Vec<pipeline::report::EvidenceRecord>)| {
            let mut copy = events.clone();
            change(&mut copy);
            capture::verify_chain(&copy)
        };
        assert!(
            mutated(&|e| {
                e.remove(1);
            })
            .is_err(),
            "a gap"
        );
        assert!(
            mutated(&|e| e[2].content["sequence"] = 2.into()).is_err(),
            "a duplicate sequence"
        );
        assert!(
            mutated(&|e| e[1].content["previous_event_id"] = "other".into()).is_err(),
            "wrong predecessor"
        );
        assert!(
            mutated(&|e| e[2].content["previous_expected_event_id"] = serde_json::Value::Null)
                .is_err(),
            "wrong expected predecessor"
        );
        assert!(
            mutated(&|e| e[3].content["expected_event_id"] = e[0].event_id.clone().into()).is_err(),
            "disposition pairs the wrong expected"
        );
        assert!(
            mutated(&|e| e[1].content["expected_event_id"] = serde_json::Value::Null).is_err(),
            "provider disposition without expected"
        );
        assert!(
            mutated(&|e| e[0].content["required"] = false.into()).is_err(),
            "expected not required"
        );
        assert!(
            mutated(&|e| e[2].content["scope_id"] = tid(99).into()).is_err(),
            "mixed scopes"
        );
    }

    #[test]
    fn corrupt_or_foreign_evidence_is_refused() {
        let fixture = ChainFixture::new();
        let task = tid(1);
        fixture.publish(&task, "attempt-a");
        fixture.write_log(&task, 1, "attempt-a", "completed");
        assert!(fixture.issues().is_empty());
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        let mut record = None;
        let mut stack = vec![common.join("gal/evidence/v1")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path
                    .to_string_lossy()
                    .contains("expected-attempt-a.record.json")
                {
                    record = Some(path);
                }
            }
        }
        let record = record.expect("published expected record");
        let original = std::fs::read(&record).unwrap();
        std::fs::write(&record, b"corrupt").unwrap();
        assert!(fixture.reasons().contains(&(
            "unknown".into(),
            "unknown".into(),
            "evidence-chain-invalid"
        )));
        std::fs::write(&record, &original).unwrap();
        assert!(fixture.issues().is_empty());
    }

    #[test]
    fn non_model_dispositions_never_stand_in_for_a_required_attempt() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let (first, second) = (tid(1), tid(2));
        fixture.publish(&first, "attempt-a");
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(fixture.dir.path(), "fixture")
                .unwrap();
        let scope = super::super::dispatch::required_scope(
            &custody,
            fixture.dir.path(),
            &fixture.prompt_path,
            "task",
            &first,
            "implement",
        )
        .unwrap();
        capture::publish_non_model_disposition(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "text-one",
            &capture::NonModelDisposition::Text {
                authority_sha256: capture::text_authority_sha256(
                    &scope.facts.prompt_sha256,
                    &first,
                    "implement",
                    &scope.facts.commit,
                ),
                result_binding: serde_json::json!({"task_id": first, "phase": "implement",
                    "commit": scope.facts.commit, "result_section": "Status"}),
            },
        )
        .unwrap();
        drop(custody);
        assert_eq!(
            fixture.reasons(),
            vec![(
                first.clone(),
                "implement".into(),
                "required-attempt-missing"
            )],
            "a text disposition must not hide the earlier required attempt"
        );
        // A text phase with no earlier obligation records its disposition and needs no log.
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(fixture.dir.path(), "fixture")
                .unwrap();
        let scope = super::super::dispatch::required_scope(
            &custody,
            fixture.dir.path(),
            &fixture.prompt_path,
            "task",
            &second,
            "implement",
        )
        .unwrap();
        capture::publish_non_model_disposition(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "text-two",
            &capture::NonModelDisposition::Text {
                authority_sha256: capture::text_authority_sha256(
                    &scope.facts.prompt_sha256,
                    &second,
                    "implement",
                    &scope.facts.commit,
                ),
                result_binding: serde_json::json!({"task_id": second, "phase": "implement",
                    "commit": scope.facts.commit, "result_section": "Status"}),
            },
        )
        .unwrap();
        // A documentation disposition must reference real accepted evidence.
        capture::publish_non_model_disposition(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "documentation-one",
            &capture::NonModelDisposition::Documentation {
                accepted_evidence_ref: serde_json::json!({
                    "run_id": scope.key.run_id, "event_id": "absent", "sha256": "2".repeat(64)
                }),
            },
        )
        .unwrap();
        drop(custody);
        let reasons = fixture.reasons();
        assert!(reasons.contains(&(second, "implement".into(), "evidence-chain-invalid")));
    }

    #[test]
    fn more_than_one_page_of_events_is_read_and_the_newest_obligation_wins() {
        let fixture = ChainFixture::new();
        let task = tid(1);
        let attempts = 130u32;
        for number in 0..attempts {
            fixture.publish(&task, &format!("attempt-{number:04}"));
        }
        for number in 0..attempts - 1 {
            fixture.write_log(
                &task,
                number + 1,
                &format!("attempt-{number:04}"),
                "completed",
            );
        }
        assert_eq!(
            fixture.reasons(),
            vec![(task.clone(), "implement".into(), "required-attempt-missing")]
        );
        fixture.write_log(
            &task,
            attempts,
            &format!("attempt-{:04}", attempts - 1),
            "completed",
        );
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn chain_reader_refuses_a_manifest_list_beyond_its_bound_and_foreign_bindings() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let task = tid(1);
        fixture.publish(&task, "attempt-a");
        fixture.publish(&task, "attempt-b");
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        let worktree =
            capture::evidence_path_text(&std::fs::canonicalize(fixture.dir.path()).unwrap());
        let prompt = capture::evidence_path_text(&fixture.prompt_path);
        let run =
            capture::plan_evidence_run_id(&common, Path::new(&worktree), &fixture.prompt_path);
        let mut total = 0usize;
        let mut after: Option<String> = None;
        loop {
            let page = store
                .list_page(
                    &run,
                    after.as_deref(),
                    pipeline::usage::store::MAX_PAGE_LIMIT,
                )
                .unwrap();
            total += page.entries.len();
            match page.next_after {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert!(total >= 4, "two attempts publish four chain records");
        assert!(
            capture::read_plan_chains_bounded(&store, &run, &worktree, &prompt, "fixture", total)
                .is_ok(),
            "a list exactly at the bound is read"
        );
        let overflow = capture::read_plan_chains_bounded(
            &store,
            &run,
            &worktree,
            &prompt,
            "fixture",
            total - 1,
        )
        .unwrap_err();
        assert!(overflow.contains("overflow"), "{overflow}");
        let foreign =
            capture::read_plan_chains(&store, &run, &worktree, "/other/prompt.md", "fixture")
                .unwrap_err();
        assert!(foreign.contains("another plan or run"), "{foreign}");
        let other_scope =
            capture::read_plan_chains(&store, &run, &worktree, &prompt, "other").unwrap_err();
        assert!(other_scope.contains("another plan or run"), "{other_scope}");
    }

    #[test]
    fn a_pinned_gate_refuses_an_attempt_that_only_a_legacy_expected_record_announces() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let task = tid(1);
        fixture.write_log(&task, 1, "attempt-v1", "completed");
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        capture::expect_attempt(
            &common,
            fixture.dir.path(),
            "pin-run-legacy",
            "fixture",
            "attempt-v1",
            "implement",
            Some(&fixture.prompt_path),
        )
        .unwrap();
        // Without a pin the legacy profile stays valid.
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        std::fs::create_dir_all(fixture.scope_dir()).unwrap();
        std::fs::write(
            fixture.scope_dir().join("preflight.receipt.md"),
            "host: none\ndispatch_mode: routed\nrun_id: pin-run-legacy\n",
        )
        .unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(task, "implement".into(), "legacy-expected-only")]
        );
    }

    const HOST_HEADERS: &str = "executor: host-subagent\nhost: claude\nactual_model: claude-sonnet-5-5\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n";

    fn write_pin_receipt(fixture: &ChainFixture, host: &str, mode: &str, run: &str) {
        std::fs::create_dir_all(fixture.scope_dir()).unwrap();
        std::fs::write(
            fixture.scope_dir().join("preflight.receipt.md"),
            format!("host: {host}\ndispatch_mode: {mode}\nrun_id: {run}\n"),
        )
        .unwrap();
    }

    fn announce_v1(fixture: &ChainFixture, run: &str, attempt: &str) {
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        super::super::usage_capture::expect_attempt(
            &common,
            fixture.dir.path(),
            run,
            "fixture",
            attempt,
            "implement",
            Some(&fixture.prompt_path),
        )
        .unwrap();
    }

    /// Writes one attempt log. A host log goes under `host-attempts`, a routed log
    /// beside the other task logs. Rewriting the same name replaces the log.
    #[allow(clippy::too_many_arguments)]
    fn write_attempt_log(
        fixture: &ChainFixture,
        task: &str,
        attempt: &str,
        start: &str,
        terminal: &str,
        headers: &str,
        host_log: bool,
    ) {
        let dir = fixture.scope_dir().join(task);
        let (dir, name) = if host_log {
            (dir.join("host-attempts"), format!("{attempt}.log.md"))
        } else {
            (dir, format!("{attempt}-000001-000001-{task}-implement.log"))
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(name),
            format!("GAL-DISPATCH-LOG v1\n{headers}task_id: {task}\nphase: implement\ntimestamp_start: {start}\nterminal_state: {terminal}\nattempt_id: {attempt}\nsession_id: fixture-session\n---STDOUT---\n"),
        )
        .unwrap();
    }

    fn publish_route(
        fixture: &ChainFixture,
        task: &str,
        attempt: &str,
        route: super::super::usage_capture::ProviderRoute,
    ) {
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(fixture.dir.path(), "fixture")
                .unwrap();
        let scope = super::super::dispatch::required_scope(
            &custody,
            fixture.dir.path(),
            &fixture.prompt_path,
            "task",
            task,
            "implement",
        )
        .unwrap();
        super::super::usage_capture::publish_provider_attempt(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            attempt,
            &route,
        )
        .unwrap();
    }

    fn history_record(fixture: &ChainFixture, run: &str, host: &str, mode: &str, until: u64) {
        use super::super::usage_capture as capture;
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        let worktree = std::fs::canonicalize(fixture.dir.path()).unwrap();
        capture::publish_pin_history(
            &common,
            &worktree,
            capture::PinHistory {
                canonical_worktree: capture::evidence_path_text(&worktree),
                canonical_prompt_path: capture::evidence_path_text(&fixture.prompt_path),
                plan_scope: "fixture".into(),
                run_id: run.into(),
                host: host.into(),
                dispatch_mode: mode.into(),
                effective_from_unix: 0,
                effective_until_unix: until,
                source_receipt_sha256: None,
            },
        )
        .unwrap();
    }

    fn history_fixture() -> ChainFixture {
        let mut fixture = ChainFixture::new();
        fixture
            .prompt_text
            .push_str("Verification Independence: DEGRADED_HOST_SUBAGENT\n");
        std::fs::write(&fixture.prompt_path, &fixture.prompt_text).unwrap();
        write_pin_receipt(&fixture, "claude", "host-subagent", "history-run");
        fixture
    }

    fn history_host(fixture: &ChainFixture, task: &str, host: &str, start: &str) {
        write_attempt_log(
            fixture,
            task,
            "history-attempt",
            start,
            "completed",
            &HOST_HEADERS.replace("host: claude", &format!("host: {host}")),
            true,
        );
    }

    #[test]
    fn pin_history_checker_switched_hosts_pass() {
        let fixture = history_fixture();
        history_record(
            &fixture,
            "history-run",
            "codex",
            "host-subagent",
            1000000000,
        );
        history_host(&fixture, &tid(1), "codex", "epoch+999999999s");
        history_host(&fixture, &tid(2), "claude", "epoch+1000000001s");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn pin_history_checker_unrecorded_host_fails() {
        let fixture = history_fixture();
        history_record(
            &fixture,
            "history-run",
            "codex",
            "host-subagent",
            1000000000,
        );
        history_host(&fixture, &tid(1), "claude", "epoch+999999999s");
        assert!(fixture
            .reasons()
            .contains(&(tid(1), "implement".into(), "executor-mismatch")));
    }

    #[test]
    fn pin_history_checker_other_run_is_ignored() {
        let fixture = history_fixture();
        history_record(&fixture, "other-run", "codex", "host-subagent", 1000000000);
        history_host(&fixture, &tid(1), "claude", "epoch+999999999s");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn pin_history_checker_switch_second_uses_new_pin() {
        let fixture = history_fixture();
        history_record(
            &fixture,
            "history-run",
            "codex",
            "host-subagent",
            1000000000,
        );
        history_host(&fixture, &tid(1), "claude", "epoch+1000000000s");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn pin_history_checker_unreadable_start_fails() {
        let fixture = history_fixture();
        history_record(
            &fixture,
            "history-run",
            "codex",
            "host-subagent",
            1000000000,
        );
        history_host(&fixture, &tid(1), "claude", "bad-time");
        assert!(!fixture.issues().is_empty());
    }

    #[test]
    fn pin_history_checker_witness_uses_its_own_pin() {
        let fixture = history_fixture();
        write_pin_receipt(&fixture, "claude", "host-subagent", "history-run");
        history_record(&fixture, "history-run", "none", "routed", 1000000000);
        let task = tid(1);
        write_attempt_log(
            &fixture,
            &task,
            "000001",
            "epoch+999999999s",
            "completed",
            "executor: codex\n",
            false,
        );
        write_attempt_log(
            &fixture,
            &task,
            "000002",
            "epoch+1000000000s",
            "no-writeback",
            "executor: codex\n",
            false,
        );
        assert!(
            !fixture.reasons().contains(&(
                task,
                "implement".into(),
                "no-writeback-without-witness"
            )),
            "{:?}",
            fixture.reasons()
        );
    }

    #[test]
    fn pin_history_checker_invalid_history_falls_back() {
        let fixture = history_fixture();
        history_record(
            &fixture,
            "history-run",
            "codex",
            "host-subagent",
            1000000000,
        );
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        fn damage(dir: &Path) -> bool {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() && damage(&path) {
                    return true;
                }
                if path.file_name().is_some_and(|name| {
                    name.to_string_lossy().starts_with("pinhist-")
                        && name.to_string_lossy().ends_with(".record.json")
                }) {
                    std::fs::write(path, []).unwrap();
                    return true;
                }
            }
            false
        }
        assert!(damage(&common.join("gal/evidence/v1")));
        history_host(&fixture, &tid(1), "claude", "epoch+999999999s");
        assert_eq!(
            fixture.reasons(),
            vec![("unknown".into(), "unknown".into(), "evidence-chain-invalid")]
        );
    }

    fn first_v2_second(fixture: &ChainFixture) -> u64 {
        let pin = super::super::pipeline_preflight::read_pin(&fixture.prompt_path).unwrap();
        required_attempts(&fixture.prompt_path, fixture.dir.path(), Some(&pin))
            .2
            .first_v2_secs
            .expect("a v2 record was published")
    }

    #[test]
    fn a_v1_only_attempt_before_the_first_v2_publication_is_valid_legacy_evidence() {
        let fixture = ChainFixture::new();
        let (early, late) = (tid(1), tid(2));
        announce_v1(&fixture, "pin-run-legacy", "attempt-early");
        write_attempt_log(
            &fixture,
            &early,
            "attempt-early",
            "epoch+1000000000s",
            "completed",
            "executor: codex\n",
            false,
        );
        fixture.publish(&late, "attempt-late");
        fixture.write_log(&late, 1, "attempt-late", "completed");
        write_pin_receipt(&fixture, "none", "routed", "pin-run-legacy");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        // The legacy checks still judge the grandfathered attempt.
        write_attempt_log(
            &fixture,
            &early,
            "attempt-early",
            "epoch+1000000000s",
            "started",
            "executor: codex\n",
            false,
        );
        assert!(
            fixture
                .reasons()
                .contains(&(early.clone(), "implement".into(), "not-completed")),
            "{:?}",
            fixture.reasons()
        );
    }

    /// A pinned run with a v1 expected record and no v2 publication. The log start and
    /// the pinned run id are the inputs under test.
    fn legacy_only_fixture(run_id: &str, start: &str) -> ChainFixture {
        let fixture = ChainFixture::new();
        let early = tid(1);
        announce_v1(&fixture, run_id, "attempt-early");
        write_attempt_log(
            &fixture,
            &early,
            "attempt-early",
            start,
            "completed",
            "executor: codex\n",
            false,
        );
        write_pin_receipt(&fixture, "none", "routed", run_id);
        fixture
    }

    #[test]
    fn a_run_pinned_before_the_v2_rule_without_v2_publication_is_legacy_evidence() {
        let before = V2_RULE_LANDED_EPOCH_SECS - 86_400;
        let fixture = legacy_only_fixture(
            &format!("{before}-4242"),
            &format!("epoch+{}s", before + 60),
        );
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn a_run_pinned_after_the_v2_rule_without_v2_publication_stays_refused() {
        let early = tid(1);
        let refused = vec![(early, "implement".to_string(), "legacy-expected-only")];
        let at = V2_RULE_LANDED_EPOCH_SECS;
        for run_start in [at, at + 3600] {
            let fixture = legacy_only_fixture(
                &format!("{run_start}-4242"),
                &format!("epoch+{}s", run_start + 60),
            );
            assert_eq!(fixture.reasons(), refused, "run {run_start}");
        }
        // A run pinned before the rule still refuses an attempt that started after it,
        // and one whose start time cannot be read.
        let before = at - 86_400;
        for start in [format!("epoch+{at}s"), "not a time".to_string()] {
            let fixture = legacy_only_fixture(&format!("{before}-4242"), &start);
            assert_eq!(fixture.reasons(), refused, "start {start}");
        }
    }

    #[test]
    fn a_v2_publication_keeps_the_original_rule_for_a_run_pinned_before_the_v2_rule() {
        let before = V2_RULE_LANDED_EPOCH_SECS - 86_400;
        let fixture = ChainFixture::new();
        let (early, late) = (tid(1), tid(2));
        let run = format!("{before}-4242");
        announce_v1(&fixture, &run, "attempt-early");
        fixture.publish(&late, "attempt-late");
        fixture.write_log(&late, 1, "attempt-late", "completed");
        write_pin_receipt(&fixture, "none", "routed", &run);
        let first = first_v2_second(&fixture);
        let refused = vec![(
            early.clone(),
            "implement".to_string(),
            "legacy-expected-only",
        )];
        // A v2 record exists, so the pin time is ignored and the original rule judges
        // the start against the first v2 record.
        for (start, valid) in [(first + 3600, false), (first, false), (first - 1, true)] {
            write_attempt_log(
                &fixture,
                &early,
                "attempt-early",
                &format!("epoch+{start}s"),
                "completed",
                "executor: codex\n",
                false,
            );
            if valid {
                assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
            } else {
                assert_eq!(fixture.reasons(), refused, "start {start}");
            }
        }
    }

    #[test]
    fn a_malformed_pinned_run_id_is_never_legacy_evidence() {
        let before = V2_RULE_LANDED_EPOCH_SECS - 86_400;
        let early = tid(1);
        let refused = vec![(early, "implement".to_string(), "legacy-expected-only")];
        // Run ids that the evidence store accepts, so the gate sees an announcement.
        for run_id in [
            "pin-run-legacy".to_string(),
            format!("{before}"),
            format!("{before}-0"),
            format!("{before}-12a"),
            format!("{before}-4242-1"),
            "0-4242".to_string(),
            "123-4242".to_string(),
            "99999999999999999999999-4242".to_string(),
        ] {
            let fixture = legacy_only_fixture(&run_id, &format!("epoch+{}s", before + 60));
            assert_eq!(fixture.reasons(), refused, "run id {run_id}");
        }
        // Forms that the store itself refuses, and the reader on its own.
        for run_id in [
            format!("{before}-"),
            format!("-{before}"),
            format!("+{before}-4242"),
            format!("{before}-4242-"),
            String::new(),
            "-".to_string(),
        ] {
            assert!(!pin_predates_v2_rule(&run_id), "run id {run_id:?}");
        }
        assert_eq!(run_id_epoch_secs(&format!("{before}-4242")), Some(before));
        assert!(pin_predates_v2_rule(&format!("{before}-4242")));
        assert!(!pin_predates_v2_rule(&format!(
            "{}-4242",
            V2_RULE_LANDED_EPOCH_SECS
        )));
    }
    #[test]
    fn a_v1_only_attempt_at_or_after_the_first_v2_publication_stays_refused() {
        let fixture = ChainFixture::new();
        let (early, late) = (tid(1), tid(2));
        announce_v1(&fixture, "pin-run-legacy", "attempt-early");
        fixture.publish(&late, "attempt-late");
        fixture.write_log(&late, 1, "attempt-late", "completed");
        write_pin_receipt(&fixture, "none", "routed", "pin-run-legacy");
        let first = first_v2_second(&fixture);
        let refused = vec![(
            early.clone(),
            "implement".to_string(),
            "legacy-expected-only",
        )];
        for start in [
            format!("epoch+{first}s"),
            format!("epoch+{}s", first + 3600),
            "2026-10-14T00:00:00Z".to_string(),
        ] {
            write_attempt_log(
                &fixture,
                &early,
                "attempt-early",
                &start,
                "completed",
                "executor: codex\n",
                false,
            );
            assert_eq!(fixture.reasons(), refused, "start {start}");
        }
        write_attempt_log(
            &fixture,
            &early,
            "attempt-early",
            &format!("epoch+{}s", first - 1),
            "completed",
            "executor: codex\n",
            false,
        );
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn a_host_attempt_without_a_route_digest_header_matches_its_obligation() {
        use super::super::usage_capture as capture;
        let mut fixture = ChainFixture::new();
        fixture
            .prompt_text
            .push_str("Verification Independence: DEGRADED_HOST_SUBAGENT\n");
        std::fs::write(&fixture.prompt_path, &fixture.prompt_text).unwrap();
        let task = tid(1);
        write_pin_receipt(&fixture, "claude", "host-subagent", "pin-run-host");
        write_attempt_log(
            &fixture,
            &task,
            "host_old_abandoned",
            "2026-11-17T18:40:58.000Z",
            "abandoned",
            &format!("{HOST_HEADERS}prior_terminal_state: started\n"),
            true,
        );
        publish_route(
            &fixture,
            &task,
            "host_new_completed",
            capture::ProviderRoute {
                resolved_mode: "host-subagent".into(),
                host_identity: Some("claude".into()),
                effective_route: Some(serde_json::json!({"host": "claude"})),
                route_sha256: Some(format!("sha256:{}", "a".repeat(64))),
                reason: String::new(),
            },
        );
        write_attempt_log(
            &fixture,
            &task,
            "host_new_completed",
            "2026-11-17T19:34:48.000Z",
            "completed",
            HOST_HEADERS,
            true,
        );
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        // A bound coordinator route digest is never compared on a host log.
        std::fs::write(
            fixture.scope_dir().join("coordinator.json"),
            serde_json::json!({"task_id": task, "phase": "implement",
                "active_attempt": {"task_id": task, "phase": "implement",
                    "route_binding": {"digest": "c".repeat(64)}}})
            .to_string(),
        )
        .unwrap();
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        // Another host identity still fails.
        write_attempt_log(
            &fixture,
            &task,
            "host_new_completed",
            "2026-11-17T19:34:48.000Z",
            "completed",
            &HOST_HEADERS.replace("host: claude", "host: codex"),
            true,
        );
        assert!(
            fixture
                .reasons()
                .contains(&(task.clone(), "implement".into(), "mode-mismatch")),
            "{:?}",
            fixture.reasons()
        );
        // A routed log cannot stand in for a host obligation.
        std::fs::remove_file(
            fixture
                .scope_dir()
                .join(&task)
                .join("host-attempts/host_new_completed.log.md"),
        )
        .unwrap();
        write_attempt_log(
            &fixture,
            &task,
            "host_new_completed",
            "2026-11-17T19:34:48.000Z",
            "completed",
            "executor: codex\n",
            false,
        );
        assert!(
            fixture
                .reasons()
                .contains(&(task, "implement".into(), "mode-mismatch")),
            "{:?}",
            fixture.reasons()
        );
    }

    #[test]
    fn a_routed_attempt_with_a_wrong_route_digest_still_fails() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let task = tid(1);
        write_pin_receipt(&fixture, "none", "routed", "pin-run-routed");
        let published = format!("sha256:{}", "a".repeat(64));
        publish_route(
            &fixture,
            &task,
            "attempt-routed",
            capture::ProviderRoute {
                resolved_mode: "routed".into(),
                host_identity: None,
                effective_route: Some(serde_json::json!({"executor": "codex"})),
                route_sha256: Some(published.clone()),
                reason: "configured-route".into(),
            },
        );
        write_attempt_log(
            &fixture,
            &task,
            "attempt-routed",
            "epoch+1795000000s",
            "completed",
            &format!("executor: codex\nroute_digest: {published}\n"),
            false,
        );
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        write_attempt_log(
            &fixture,
            &task,
            "attempt-routed",
            "epoch+1795000000s",
            "completed",
            &format!("executor: codex\nroute_digest: sha256:{}\n", "b".repeat(64)),
            false,
        );
        assert_eq!(
            fixture.reasons(),
            vec![(task, "implement".into(), "mode-mismatch")]
        );
    }

    #[test]
    fn a_phase_with_a_documentation_checkpoint_and_no_model_obligation_keeps_legacy_attempts() {
        use super::super::usage_capture as capture;
        use sha2::{Digest, Sha256};
        let fixture = ChainFixture::new();
        let task = tid(1);
        announce_v1(&fixture, "pin-run-doc", "attempt-doc");
        write_attempt_log(
            &fixture,
            &task,
            "attempt-doc",
            "2099-01-01T00:00:00.000Z",
            "completed",
            "executor: codex\n",
            false,
        );
        write_pin_receipt(&fixture, "none", "routed", "pin-run-doc");
        assert_eq!(
            fixture.reasons(),
            vec![(task.clone(), "implement".into(), "legacy-expected-only")],
            "no documentation checkpoint and no v2 record yet"
        );
        let common = super::super::usage::git_common_dir_in(fixture.dir.path()).unwrap();
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(fixture.dir.path(), "fixture")
                .unwrap();
        let scope = super::super::dispatch::required_scope(
            &custody,
            fixture.dir.path(),
            &fixture.prompt_path,
            "task",
            &task,
            "implement",
        )
        .unwrap();
        let accepted_content = serde_json::json!({"accepted": true});
        let accepted_hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&accepted_content).unwrap())
        );
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: "documentation-accepted-fixture".into(),
                operation_id: "documentation-accepted-fixture".into(),
                run_id: scope.key.run_id.clone(),
                plan_generation: Some(scope.key.plan_scope.clone()),
                task_id: Some(task.clone()),
                attempt_id: None,
                parent_attempt_id: None,
                phase: "implement".into(),
                source_kind: "documentation-accepted".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: accepted_hash.clone(),
                content: accepted_content,
            })
            .unwrap();
        capture::publish_non_model_disposition(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "documentation-fixture",
            &capture::NonModelDisposition::Documentation {
                accepted_evidence_ref: serde_json::json!({
                    "run_id": scope.key.run_id,
                    "event_id": "documentation-accepted-fixture",
                    "sha256": accepted_hash,
                }),
            },
        )
        .unwrap();
        drop(custody);
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    }

    #[test]
    fn a_positive_text_disposition_must_carry_the_authority_its_facts_derive() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let task = tid(1);
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(fixture.dir.path(), "fixture")
                .unwrap();
        let scope = super::super::dispatch::required_scope(
            &custody,
            fixture.dir.path(),
            &fixture.prompt_path,
            "task",
            &task,
            "implement",
        )
        .unwrap();
        let binding = serde_json::json!({"task_id": task, "phase": "implement",
            "commit": scope.facts.commit, "result_section": "Status"});
        capture::publish_non_model_disposition(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "text-forged",
            &capture::NonModelDisposition::Text {
                authority_sha256: "f".repeat(64),
                result_binding: binding.clone(),
            },
        )
        .unwrap();
        drop(custody);
        assert!(fixture.reasons().contains(&(
            "unknown".into(),
            "unknown".into(),
            "evidence-chain-invalid"
        )));
    }

    #[test]
    fn a_text_disposition_with_a_foreign_result_binding_is_refused() {
        use super::super::usage_capture as capture;
        let fixture = ChainFixture::new();
        let task = tid(1);
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(fixture.dir.path(), "fixture")
                .unwrap();
        let scope = super::super::dispatch::required_scope(
            &custody,
            fixture.dir.path(),
            &fixture.prompt_path,
            "task",
            &task,
            "implement",
        )
        .unwrap();
        capture::publish_non_model_disposition(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "text-foreign",
            &capture::NonModelDisposition::Text {
                authority_sha256: capture::text_authority_sha256(
                    &scope.facts.prompt_sha256,
                    &task,
                    "implement",
                    &scope.facts.commit,
                ),
                result_binding: serde_json::json!({"task_id": tid(7), "phase": "implement",
                    "commit": scope.facts.commit, "result_section": "Status"}),
            },
        )
        .unwrap();
        drop(custody);
        assert!(fixture.reasons().contains(&(
            "unknown".into(),
            "unknown".into(),
            "evidence-chain-invalid"
        )));
    }

    #[test]
    fn pinned_run_chain_stays_visible_through_its_binding_after_the_pin_is_removed() {
        let fixture = ChainFixture::new();
        let task = tid(1);
        let pin = fixture.scope_dir().join("preflight.receipt.md");
        std::fs::create_dir_all(fixture.scope_dir()).unwrap();
        std::fs::write(
            &pin,
            "host: none\ndispatch_mode: routed\nrun_id: pin-run-1\n",
        )
        .unwrap();
        fixture.publish(&task, "attempt-a");
        fixture.write_log(&task, 1, "attempt-a", "completed");
        assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        std::fs::remove_dir_all(fixture.scope_dir().join(&task)).unwrap();
        std::fs::remove_file(&pin).unwrap();
        assert_eq!(
            fixture.reasons(),
            vec![(task.clone(), "implement".into(), "required-attempt-missing")],
            "removing the pin must not hide the bound run"
        );
        let refused = fixture.publish_as("task", &task, "implement", "attempt-b");
        assert!(
            refused
                .unwrap_err()
                .contains("absent beside an existing run binding"),
            "no manual fallback beside an existing binding"
        );
    }

    #[test]
    fn stop_vocabulary_prefixes_map_to_stop_tokens() {
        assert_eq!(
            blocked_reason_stop_token("design-defect:gate"),
            Some("design-defect")
        );
        assert_eq!(
            blocked_reason_stop_token("format-repair:test"),
            Some("format-repair")
        );
        assert_eq!(
            blocked_reason_stop_token("format-repair-exhausted:test"),
            Some("gal-defect")
        );
        assert_eq!(
            blocked_reason_stop_token("executor-failure:audit"),
            Some("gal-defect")
        );
        for other in [
            "retry-limit-exhausted",
            "security-or-protected-path-finding",
            "format-repair",
            "executor-failure",
            "host-checkpoint-pending",
        ] {
            assert_eq!(blocked_reason_stop_token(other), None, "{other}");
        }
    }

    #[test]
    fn stop_vocabulary_gal_defect_reasons_are_closed() {
        assert_eq!(
            GAL_DEFECT_REASONS,
            ["format-repair-exhausted", "executor-failure"]
        );
        assert_eq!(
            gal_defect_reason("format-repair-exhausted:test"),
            Some("format-repair-exhausted")
        );
        assert_eq!(
            gal_defect_reason("executor-failure:fix"),
            Some("executor-failure")
        );
        assert_eq!(gal_defect_reason("format-repair:test"), None);
        assert_eq!(gal_defect_reason("design-defect:gate"), None);
        let tuple = coordinator_stop_tuple("executor-failure:audit").unwrap();
        assert_eq!(tuple.decision, "gal-defect");
        assert_eq!(tuple.reason, "executor-failure");
        assert!(tuple.voluntary_response_authorized);
        assert_eq!(tuple.continue_action, NO_CONTINUE_ACTION);
        let tuple = coordinator_stop_tuple("format-repair:test").unwrap();
        assert_eq!(
            (
                tuple.decision.as_str(),
                tuple.reason.as_str(),
                tuple.voluntary_response_authorized,
                tuple.continue_action.as_str()
            ),
            ("format-repair", "none", false, NO_CONTINUE_ACTION)
        );
        assert!(valid_continue_action("format-repair", NO_CONTINUE_ACTION));
        assert!(valid_continue_action("gal-defect", NO_CONTINUE_ACTION));
    }

    #[test]
    fn stop_vocabulary_archive_dir_maps_reason_to_kind() {
        let task = tid(1);
        assert_eq!(
            stop_archive_dir("scope", &task, "format-repair:test", 0).as_deref(),
            Some(format!(".dev/pipeline/scope/{task}/format-resend/test/attempt-1").as_str())
        );
        assert_eq!(
            stop_archive_dir("scope", &task, "format-repair-exhausted:audit", 1).as_deref(),
            Some(format!(".dev/pipeline/scope/{task}/format-resend/audit/attempt-2").as_str())
        );
        assert_eq!(
            stop_archive_dir("scope", &task, "executor-failure:fix", 2).as_deref(),
            Some(format!(".dev/pipeline/scope/{task}/executor-redispatch/fix/attempt-3").as_str())
        );
        assert_eq!(
            stop_archive_dir("scope", &task, "design-defect:gate", 0),
            None
        );
    }
}
